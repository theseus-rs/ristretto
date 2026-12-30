use crate::Error::{ClassNotFound, InternalError};
use crate::module::{ModuleDescriptor, ModuleDescriptorCache, ResolvedConfiguration};
use crate::{Class, ClassLoaderType, ClassPath, ClassPathEntry, GcObjectWeak, Result, Value};
use ahash::{AHashMap, RandomState};
use dashmap::DashMap;
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Constant, ConstantPool, JAVA_1_0_2, JavaStr, JavaString,
};
use ristretto_gc::ObjectHeader;
use ristretto_gc::sync::RwLock;
use std::borrow::Cow;
use std::fmt::Display;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicPtr, AtomicU16, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};

/// Synchronous lock for module configuration to avoid async overhead on every class load.
type ModuleConfigLock = RwLock<Option<Arc<ResolvedConfiguration>>>;

/// CDS background-constructed `Class` cache attached only to the bootstrap loader.
pub(crate) type CdsPrebuiltClasses = DashMap<Box<str>, Arc<Class>, RandomState>;

// Recursive loading needs an erased future to bound Send checking on nightly.
// WASM I/O futures do not require Send, matching the VM's async boundaries.
#[cfg(not(target_family = "wasm"))]
type ClassLoadFuture<'a> = Pin<Box<dyn Future<Output = Result<(Arc<Class>, bool)>> + Send + 'a>>;
#[cfg(target_family = "wasm")]
type ClassLoadFuture<'a> = Pin<Box<dyn Future<Output = Result<(Arc<Class>, bool)>> + 'a>>;

// All arrays share these constants. Cloning this template allocates one constant
// pool vector and borrows the fixed UTF-8 names instead of allocating each name.
static ARRAY_CLASS_TEMPLATE: LazyLock<Result<ClassFile<'static>>> = LazyLock::new(|| {
    fn add_class(pool: &mut ConstantPool<'static>, name: &'static str) -> Result<u16> {
        let index = pool.add(Constant::Utf8(Cow::Borrowed(JavaStr::try_from_str(name)?)))?;
        Ok(pool.add(Constant::Class(index))?)
    }
    let mut constant_pool = ConstantPool::new();
    let this_class = add_class(&mut constant_pool, "")?; // Array name replaces UTF-8 entry 1.
    let super_class = add_class(&mut constant_pool, "java/lang/Object")?;
    let cloneable = add_class(&mut constant_pool, "java/lang/Cloneable")?;
    let serializable = add_class(&mut constant_pool, "java/io/Serializable")?;
    Ok(ClassFile {
        version: JAVA_1_0_2,
        constant_pool,
        access_flags: ClassAccessFlags::PUBLIC
            | ClassAccessFlags::FINAL
            | ClassAccessFlags::ABSTRACT,
        this_class,
        super_class,
        interfaces: vec![cloneable, serializable],
        ..Default::default()
    })
});

/// Implementation of a Java class loader.
///
/// # References
///
/// - [JVMS §5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html)
#[derive(Debug)]
pub struct ClassLoader {
    this: Weak<Self>,
    bindings: Arc<crate::loading_constraints::LoaderBindings>,
    name: String,
    loader_type: Option<ClassLoaderType>,
    class_path: ClassPath,
    /// Additional class path entries appended at runtime (e.g., via `Instrumentation.appendTo*ClassLoaderSearch`).
    extra_class_path: Arc<RwLock<Vec<ClassPathEntry>>>,
    parent: Arc<RwLock<Option<Arc<Self>>>>,
    classes: Arc<RwLock<AHashMap<JavaString, Arc<Class>>>>,
    /// Weak cache for array classes whose base component is a weak hidden class, avoiding
    /// pinning the hidden class strongly from its defining loader.
    weak_classes: Arc<RwLock<AHashMap<JavaString, Weak<Class>>>>,
    /// Whether this loader represents a user-defined Java `ClassLoader` eligible for JLS §12.7
    /// class-loader unloading when unreachable.
    unloadable: bool,
    /// Set once this custom class loader has been cleared for unloading.
    unloaded: Arc<std::sync::atomic::AtomicBool>,
    object: Arc<RwLock<Option<Value>>>,
    /// Weak reference to the Java `ClassLoader` object when `unloadable` is `true`.
    weak_object: Arc<RwLock<Option<GcObjectWeak>>>,
    /// Raw [`ObjectHeader`] pointer of the Java `ClassLoader` object for lock-free GC tracing.
    object_header: Arc<AtomicPtr<ObjectHeader>>,
    /// Module configuration for JPMS support.
    /// When set, the class loader will determine module names from packages during class loading.
    /// Uses a synchronous lock to avoid async overhead on every class load.
    module_configuration: Arc<ModuleConfigLock>,
    /// System module descriptors cached for the lifetime of this class loader.
    module_descriptor_cache: Arc<ModuleDescriptorCache>,
    /// Target VM class file major version (e.g., `52` for Java 8, `69` for Java 25), used for
    /// JFR load-time event class preparation.
    java_class_file_major: AtomicU16,
    /// Optional CDS background-constructed `Class` cache attached only to the bootstrap loader.
    cds_prebuilt: OnceLock<Arc<CdsPrebuiltClasses>>,
}

impl ClassLoader {
    /// Create a permanently rooted class loader with the given name and class path.
    pub fn new<S: AsRef<str>>(name: S, class_path: ClassPath) -> Arc<Self> {
        Self::new_inner(name.as_ref(), None, class_path, false)
    }

    /// Create a user-defined Java class loader eligible for JLS §12.7 class unloading.
    pub fn new_custom<S: AsRef<str>>(name: S, class_path: ClassPath) -> Arc<Self> {
        Self::new_inner(name.as_ref(), None, class_path, true)
    }

    /// Create a built-in class loader with the name defined by the Java runtime.
    #[must_use]
    pub fn new_builtin(loader_type: ClassLoaderType, class_path: ClassPath) -> Arc<Self> {
        Self::new_inner(loader_type.name(), Some(loader_type), class_path, false)
    }

    fn new_inner(
        name: &str,
        loader_type: Option<ClassLoaderType>,
        class_path: ClassPath,
        unloadable: bool,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| Self {
            this: weak_self.clone(),
            bindings: Arc::default(),
            name: name.to_string(),
            loader_type,
            class_path,
            extra_class_path: Arc::new(RwLock::new(Vec::new())),
            parent: Arc::new(RwLock::new(None)),
            classes: Arc::new(RwLock::new(AHashMap::default())),
            weak_classes: Arc::new(RwLock::new(AHashMap::default())),
            unloadable,
            unloaded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            object: Arc::new(RwLock::new(None)),
            weak_object: Arc::new(RwLock::new(None)),
            object_header: Arc::new(AtomicPtr::new(std::ptr::null_mut())),
            module_configuration: Arc::new(ModuleConfigLock::new(None)),
            module_descriptor_cache: Arc::new(ModuleDescriptorCache::default()),
            java_class_file_major: AtomicU16::new(0),
            cds_prebuilt: OnceLock::new(),
        })
    }

    /// Attaches a CDS prebuild seed to this bootstrap class loader, pre-sizing its loaded-class
    /// map and launching background workers that construct `Arc<Class>` metadata in parallel.
    pub fn start_cds_prebuild(&self, seed: crate::CdsPrebuildSeed) {
        let count = seed.ordered_names.len();
        self.classes.write().reserve(count);
        let prebuilt = Arc::new(DashMap::with_capacity_and_hasher_and_shard_amount(
            count,
            RandomState::new(),
            16,
        ));
        if self.cds_prebuilt.set(Arc::clone(&prebuilt)).is_ok() {
            seed.spawn_class_workers(&self.this, &prebuilt);
        } else {
            seed.spawn_classfile_workers();
        }
    }

    /// Returns `true` if this class loader is a user-defined loader eligible for JLS §12.7
    /// class unloading.
    #[inline]
    #[must_use]
    pub const fn is_unloadable(&self) -> bool {
        self.unloadable
    }

    /// Returns `true` if this custom class loader has been unloaded by GC.
    #[inline]
    #[must_use]
    pub fn is_unloaded(&self) -> bool {
        self.unloaded.load(Ordering::Acquire)
    }

    /// Returns the raw [`ObjectHeader`] pointer of this loader's Java `ClassLoader` object, or
    /// null if none is attached or the loader has been cleared for unloading.
    #[inline]
    #[must_use]
    pub fn object_header_raw(&self) -> *mut ObjectHeader {
        self.object_header.load(Ordering::Acquire)
    }

    /// Returns a cloned weak handle to this unloadable loader's Java `ClassLoader` object, if any.
    #[must_use]
    pub fn weak_object(&self) -> Option<GcObjectWeak> {
        self.weak_object.read().clone()
    }

    /// Drops dead weak-hidden array cache entries and expired loading constraint bindings.
    pub fn prune_weak_classes(&self) {
        self.weak_classes
            .write()
            .retain(|_, weak| weak.strong_count() > 0);
        self.bindings.prune_unloaded();
    }

    /// Best-effort non-blocking prune of weak-hidden array caches and loading constraints across
    /// this loader and any unlocked parent loaders (used during post-sweep class unloading).
    pub fn prune_weak_classes_chain(&self) {
        self.prune_weak_classes();
        let mut parent = self.parent.try_read().and_then(|g| g.clone());
        while let Some(loader) = parent {
            loader.prune_weak_classes();
            parent = loader.parent.try_read().and_then(|g| g.clone());
        }
    }

    /// Clears references retained by an unreachable custom class loader during post-sweep
    /// class-loader unloading.
    pub fn clear_for_unload(&self) {
        self.unloaded.store(true, Ordering::Release);
        self.object_header
            .store(std::ptr::null_mut(), Ordering::Release);
        *self.weak_object.write() = None;
        self.weak_classes.write().clear();
        self.bindings.prune_unloaded();
        if let Some(mut classes) = self.classes.try_write() {
            classes.clear();
        }
        if let Some(mut parent) = self.parent.try_write() {
            *parent = None;
        }
    }

    /// Marks this custom class loader as unloaded and clears its retained references.
    pub fn mark_unloaded(&self) {
        self.clear_for_unload();
    }

    /// Get the name of the class loader.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get the role of this built-in class loader, or `None` for a custom class loader.
    #[must_use]
    pub fn loader_type(&self) -> Option<ClassLoaderType> {
        self.loader_type
    }

    /// Get the class path.
    #[must_use]
    pub fn class_path(&self) -> &ClassPath {
        &self.class_path
    }

    /// Append a class path entry dynamically (used by `-javaagent` and
    /// `Instrumentation.appendTo{Bootstrap,System}ClassLoaderSearch`).
    pub fn append_class_path_entry(&self, entry: ClassPathEntry) {
        self.extra_class_path.write().push(entry);
    }

    /// Read raw class file bytes from this loader's class path (including dynamically appended
    /// entries) without mutating shared `Image` or `Jar` caches.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class_bytes(&self, class_name: &str) -> Result<(Vec<u8>, Option<String>)> {
        let include_code_source = self.parent().await.is_some();
        if let Ok(found) = self
            .class_path
            .read_class_bytes_with_code_source(class_name, include_code_source)
            .await
        {
            return Ok(found);
        }
        let extra = self.extra_class_path.read().clone();
        for entry in &extra {
            if let Ok(bytes) = entry.read_class_bytes(class_name).await {
                let code_source_url = if include_code_source {
                    ClassPath::code_source_url_for_entry(entry)
                } else {
                    None
                };
                return Ok((bytes, code_source_url));
            }
        }
        Err(ClassNotFound(class_name.to_string()))
    }

    /// Read a resource from this loader's class path (including dynamically appended entries).
    ///
    /// # Errors
    ///
    /// if a matching resource cannot be read.
    pub async fn read_resource_bytes(
        &self,
        module: Option<&str>,
        name: &str,
    ) -> Result<Option<Vec<u8>>> {
        if let Some(bytes) = self.class_path.read_resource(module, name).await? {
            return Ok(Some(bytes));
        }
        let extra = self.extra_class_path.read().clone();
        for entry in &extra {
            if let Some(bytes) = entry.read_resource(module, name).await? {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }

    /// Return all classes whose loading was initiated by this class loader (including delegated
    /// definitions recorded in loading constraints).
    #[must_use]
    pub fn initiated_classes(&self) -> Vec<Arc<Class>> {
        self.bindings.loaded_classes()
    }

    /// Set the target VM class file major version on this class loader.
    pub fn set_java_class_file_major(&self, major: u16) {
        self.java_class_file_major.store(major, Ordering::Release);
    }

    /// Get the target VM class file major version, walking up to parent loaders if unset.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn java_class_file_major(&self) -> u16 {
        let local = self.java_class_file_major.load(Ordering::Acquire);
        if local != 0 {
            return local;
        }
        let mut current = self.parent_sync();
        while let Some(loader) = current {
            let major = loader.java_class_file_major.load(Ordering::Acquire);
            if major != 0 {
                return major;
            }
            current = loader.parent_sync();
        }
        0
    }

    /// Returns `true` if `super_name` is `jdk/jfr/Event`, `jdk/internal/event/Event`, or a
    /// subclass of either, checking already-loaded classes first and peeking class path entries
    /// without altering loader caches.
    pub async fn is_jfr_event_superclass(&self, super_name: &str) -> bool {
        if crate::jfr::is_jfr_event_base(super_name) {
            return true;
        }
        if crate::jfr::is_definitely_not_jfr_event_superclass(super_name) {
            return false;
        }
        if let Ok(java_name) = JavaStr::try_from_str(super_name)
            && let Some(loaded) = self.find_loaded_sync(java_name)
        {
            return loaded.is_jfr_event_hierarchy();
        }

        let mut current = super_name.to_string();
        for _ in 0..32 {
            if crate::jfr::is_jfr_event_base(&current) {
                return true;
            }
            if crate::jfr::is_definitely_not_jfr_event_superclass(&current) {
                return false;
            }
            if let Ok(java_name) = JavaStr::try_from_str(&current)
                && let Some(loaded) = self.find_loaded(java_name).await
            {
                return loaded.is_jfr_event_hierarchy();
            }
            let Some(next_super) = self.peek_superclass_name(&current).await else {
                return false;
            };
            if next_super == current {
                return false;
            }
            current = next_super;
        }
        false
    }

    async fn peek_superclass_name(&self, class_name: &str) -> Option<String> {
        let mut current = self.this.upgrade();
        while let Some(loader) = current {
            if let Ok(cf) = loader
                .class_path
                .read_class_with_code_source(class_name, false)
                .await
            {
                if cf.super_class == 0 {
                    return None;
                }
                return cf
                    .constant_pool
                    .try_get_class(cf.super_class)
                    .ok()
                    .map(|s| s.to_str_lossy().into_owned());
            }
            let extra = loader.extra_class_path.read().clone();
            for entry in &extra {
                if let Ok(cf) = entry.read_class_shared(class_name).await {
                    if cf.super_class == 0 {
                        return None;
                    }
                    return cf
                        .constant_pool
                        .try_get_class(cf.super_class)
                        .ok()
                        .map(|s| s.to_str_lossy().into_owned());
                }
            }
            current = loader.parent().await;
        }
        None
    }

    async fn prepare_jfr_for_class_file(
        &self,
        class_file: &mut Arc<ClassFile<'static>>,
    ) -> Result<crate::jfr::JfrPreparation> {
        let class_name = class_file.class_name()?.to_str_lossy();
        let is_base = crate::jfr::is_jfr_event_base(&class_name);
        let is_event_subclass = if is_base || class_file.super_class == 0 {
            false
        } else if let Ok(super_name) = class_file
            .constant_pool
            .try_get_class(class_file.super_class)
        {
            let super_str = super_name.to_str_lossy();
            if crate::jfr::is_definitely_not_jfr_event_superclass(&super_str) {
                false
            } else {
                self.is_jfr_event_superclass(&super_str).await
            }
        } else {
            false
        };
        if !is_base && !is_event_subclass {
            return Ok(crate::jfr::JfrPreparation::default());
        }
        let major = self.java_class_file_major().await;
        crate::jfr::prepare_jfr_class_file(Arc::make_mut(class_file), major, is_event_subclass)
    }

    /// Create and cache a class owned by this loader from a freshly parsed `ClassFile` (used after
    /// load-time `ClassFileTransformer` execution).
    ///
    /// # Errors
    ///
    /// if the class cannot be constructed or violates loading constraints.
    pub async fn define_class_from_file(
        &self,
        class_file: ClassFile<'static>,
        retransform_base_bytes: Option<Arc<[u8]>>,
    ) -> Result<(Arc<Class>, bool)> {
        let mut class_file = Arc::new(class_file);
        let jfr_prep = self.prepare_jfr_for_class_file(&mut class_file).await?;
        let class_name = class_file.class_name()?.to_owned();
        let class_name_str = class_name.to_str_lossy();
        let class = Class::from_shared(Some(self.this.clone()), class_file)?;
        if let Some(base_bytes) = retransform_base_bytes {
            class.set_retransform_base_bytes(Some(base_bytes));
        }
        class.apply_jfr_preparation(&jfr_prep);
        self.set_class_module_name(&class, &class_name_str)?;
        self.cache_class(class_name, class)
    }

    #[inline]
    /// Synchronously get the parent class loader.
    pub fn parent_sync(&self) -> Option<Arc<Self>> {
        self.parent.read().clone()
    }

    /// Get the parent class loader.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn parent(&self) -> Option<Arc<Self>> {
        self.parent_sync()
    }

    /// Set the parent class loader.
    #[expect(
        clippy::unused_async,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn set_parent(&self, parent: Option<Arc<Self>>) {
        let mut parent_guard = self.parent.write();
        *parent_guard = parent;
    }

    /// Load a class by name.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub async fn load(&self, name: &JavaStr) -> Result<Arc<Class>> {
        self.load_with_status(name).await.map(|(class, _)| class)
    }

    /// Load a class by name with a boolean status indicating if the class was loaded previously.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub async fn load_with_status(&self, class_name: &JavaStr) -> Result<(Arc<Class>, bool)> {
        let class_name_internal: Cow<'_, JavaStr> =
            if memchr::memchr(b'.', class_name.as_bytes()).is_none() {
                Cow::Borrowed(class_name)
            } else {
                // '.' and '/' are both single-byte ASCII; replacing one with
                // the other preserves MUTF-8 validity.
                let mut bytes = class_name.as_bytes().to_vec();
                for b in &mut bytes {
                    if *b == b'.' {
                        *b = b'/';
                    }
                }
                // SAFETY: class_name is already valid MUTF-8 and replacing ASCII '.'
                // with ASCII '/' preserves MUTF-8 validity.
                #[expect(unsafe_code)]
                Cow::Owned(unsafe { JavaString::from_mutf8_unchecked(bytes) })
            };

        // Check if the class is already loaded in this class loader.
        if let Some(class) = self.find_loaded_local_internal(&class_name_internal) {
            return Ok((class, true));
        }

        // Fast synchronous check of parent-chain caches avoids `Box::pin` allocations
        // and async state machines on the overwhelming cached-delegation hit path.
        if !class_name_internal.as_bytes().starts_with(b"[") {
            if let Some(result) = self.find_cached_delegated(&class_name_internal, 0) {
                return Ok((result?, true));
            }
            if let Some(parent) = self.parent_sync() {
                match parent.load_with_status_boxed(&class_name_internal).await {
                    Ok((class, loaded)) => {
                        self.record_initiated(&class)?;
                        return Ok((class, loaded));
                    }
                    Err(error @ crate::Error::LoadingConstraint(_)) => return Err(error),
                    Err(_) => {}
                }
            }
        }
        // An empty path cannot supply an ordinary definition. Avoid allocating
        // the I/O future (and a second not-found error) for these common misses.
        if !class_name_internal.as_bytes().starts_with(b"[")
            && self.class_path.iter().next().is_none()
            && self.extra_class_path.read().is_empty()
        {
            return Err(ClassNotFound(class_name_internal.to_rust_string()));
        }
        // Fast synchronous hit on CDS background-constructed bootstrap classes, avoiding
        // `Box::pin(load_uncached)`, JFR probes, and single-threaded `Class::from_shared`.
        if !class_name_internal.as_bytes().starts_with(b"[")
            && let Some(prebuilt) = self.cds_prebuilt.get()
        {
            let name_str = class_name_internal.to_str_lossy();
            if let Some((_, class)) = prebuilt.remove(name_str.as_ref()) {
                self.reconcile_prebuilt_module_name(&class, name_str.as_ref())?;
                return self.cache_class(class_name_internal.into_owned(), class);
            }
        }
        // Keep the large I/O/synthesis future off the cached lookup path.
        self.load_uncached(&class_name_internal).await
    }

    /// Synchronously look up an already-loaded class in this loader or its parent chain,
    /// recording this loader as an initiating loader when found via parent delegation.
    ///
    /// Returns `None` if the class has not yet been loaded (or if an array class is not cached
    /// locally in this loader).
    #[inline]
    pub fn find_loaded_or_delegated_sync(
        &self,
        class_name: &JavaStr,
    ) -> Option<Result<Arc<Class>>> {
        let class_name_internal: Cow<'_, JavaStr> =
            if memchr::memchr(b'.', class_name.as_bytes()).is_none() {
                Cow::Borrowed(class_name)
            } else {
                let mut bytes = class_name.as_bytes().to_vec();
                for b in &mut bytes {
                    if *b == b'.' {
                        *b = b'/';
                    }
                }
                // SAFETY: `class_name` is valid MUTF-8 and replacing ASCII '.' with '/' preserves it.
                #[expect(unsafe_code)]
                Cow::Owned(unsafe { JavaString::from_mutf8_unchecked(bytes) })
            };
        if let Some(class) = self.find_loaded_local_internal(&class_name_internal) {
            return Some(Ok(class));
        }
        if !class_name_internal.as_bytes().starts_with(b"[") {
            return self.find_cached_delegated(&class_name_internal, 0);
        }
        None
    }

    /// Synchronously look up a class cached directly in this loader without consulting parents.
    #[inline]
    pub fn find_loaded_local_sync(&self, class_name_internal: &JavaStr) -> Option<Arc<Class>> {
        self.find_loaded_local_internal(class_name_internal)
    }

    /// Synchronously look up a class cached in this loader or any parent loader.
    #[inline]
    pub fn find_loaded_sync(&self, class_name_internal: &JavaStr) -> Option<Arc<Class>> {
        if let Some(class) = self.find_loaded_local_internal(class_name_internal) {
            return Some(class);
        }
        let mut parent = self.parent_sync();
        while let Some(loader) = parent {
            if let Some(class) = loader.find_loaded_local_internal(class_name_internal) {
                return Some(class);
            }
            parent = loader.parent_sync();
        }
        None
    }

    #[inline]
    fn find_loaded_local_internal(&self, class_name_internal: &JavaStr) -> Option<Arc<Class>> {
        if let Some(class) = self.classes.read().get(class_name_internal) {
            return Some(Arc::clone(class));
        }
        self.weak_classes
            .read()
            .get(class_name_internal)
            .and_then(Weak::upgrade)
    }

    fn find_cached_delegated(
        &self,
        class_name_internal: &JavaStr,
        depth: usize,
    ) -> Option<Result<Arc<Class>>> {
        if depth >= 64 {
            return None;
        }
        let parent = self.parent_sync()?;
        if let Some(class) = parent.find_loaded_local_internal(class_name_internal) {
            return Some(self.record_initiated(&class).map(|()| class));
        }
        let result = parent.find_cached_delegated(class_name_internal, depth + 1)?;
        Some(match result {
            Ok(class) => self.record_initiated(&class).map(|()| class),
            Err(error) => Err(error),
        })
    }

    fn load_with_status_boxed<'a>(&'a self, class_name: &'a JavaStr) -> ClassLoadFuture<'a> {
        Box::pin(self.load_with_status(class_name))
    }

    fn load_uncached<'a>(&'a self, class_name: &'a JavaStr) -> ClassLoadFuture<'a> {
        Box::pin(async move {
            let class_name_str = class_name.to_str_lossy();
            if class_name_str.starts_with('[') {
                return self.load_array_class(class_name, &class_name_str).await;
            }

            let include_code_source = self.parent_sync().is_some();
            if let Ok(mut class_file) = self
                .class_path
                .read_class_with_code_source(class_name_str.as_ref(), include_code_source)
                .await
            {
                let jfr_prep = self.prepare_jfr_for_class_file(&mut class_file).await?;
                let class = Class::from_shared(Some(self.this.clone()), class_file)?;
                class.apply_jfr_preparation(&jfr_prep);
                self.set_class_module_name(&class, &class_name_str)?;
                return self.cache_class(class_name.to_owned(), class);
            }
            let extra = self.extra_class_path.read().clone();
            for entry in &extra {
                if let Ok(mut class_file) = entry.read_class_shared(class_name_str.as_ref()).await {
                    let code_source_url = if include_code_source {
                        ClassPath::code_source_url_for_entry(entry)
                    } else {
                        None
                    };
                    if class_file.code_source_url != code_source_url {
                        Arc::make_mut(&mut class_file).code_source_url = code_source_url;
                    }
                    let jfr_prep = self.prepare_jfr_for_class_file(&mut class_file).await?;
                    let class = Class::from_shared(Some(self.this.clone()), class_file)?;
                    class.apply_jfr_preparation(&jfr_prep);
                    self.set_class_module_name(&class, &class_name_str)?;
                    return self.cache_class(class_name.to_owned(), class);
                }
            }
            Err(ClassNotFound(class_name.to_rust_string()))
        })
    }

    /// Return the local filesystem path of the signed JAR matching `code_source_url` in this
    /// class loader's classpath (or dynamically appended classpath entries), if any.
    pub async fn signed_jar_path_for_code_source(
        &self,
        code_source_url: &str,
    ) -> Option<std::path::PathBuf> {
        if code_source_url.ends_with('/') {
            return None;
        }
        if let Some(path) = self
            .class_path
            .signed_jar_path_for_code_source(code_source_url)
            .await
        {
            return Some(path);
        }
        let extra = self.extra_class_path.read().clone();
        for entry in &extra {
            if let ClassPathEntry::Jar(jar) = entry
                && ClassPath::code_source_url_for_entry(entry).as_deref() == Some(code_source_url)
                && let Some(local_path) = jar.local_path().await
                && jar.has_signature_files().await.unwrap_or(false)
            {
                return Some(local_path);
            }
        }
        None
    }

    /// Reconciles the module name stamped on a CDS-prebuilt class against this loader's active
    /// `module_configuration` (if installed) or JEP 261 default-root membership.
    fn reconcile_prebuilt_module_name(&self, class: &Arc<Class>, class_name: &str) -> Result<()> {
        let config_guard = self.module_configuration.read();
        if let Some(config) = config_guard.as_ref() {
            let package = Self::package_from_class_name(class_name);
            let expected = config.find_module_for_package(package);
            if class.module_name()?.as_deref() != expected {
                class.set_module_name_str(expected)?;
            }
            return Ok(());
        }
        drop(config_guard);

        if let Some(module_name) = class.module_name()?
            && let Some(jimage_path) = self.class_path.first_image_path()
            && !self
                .module_descriptor_cache
                .is_default_system_module(jimage_path, &module_name)
        {
            class.set_module_name_str(None)?;
        }
        Ok(())
    }

    /// Determines and sets the module name for a class based on its package.
    ///
    /// Uses the explicit module configuration when installed, or falls back directly to this
    /// loader's runtime `jimage` entry for default system modules so classpath startups avoid
    /// eager JPMS graph resolution.
    fn set_class_module_name(&self, class: &Arc<Class>, class_name: &str) -> Result<()> {
        let config_guard = self.module_configuration.read();
        if let Some(config) = config_guard.as_ref() {
            // Extract package from class name (e.g., "java/lang/String" -> "java/lang")
            let package = Self::package_from_class_name(class_name);
            if let Some(module_name) = config.find_module_for_package(package) {
                class.set_module_name_str(Some(module_name))?;
            }
            return Ok(());
        }
        drop(config_guard);

        if let Some((jimage_path, module_name)) =
            self.class_path.image_module_info_for_class(class_name)
            && self
                .module_descriptor_cache
                .is_default_system_module(jimage_path, &module_name)
        {
            class.set_module_name_str(Some(module_name.as_ref()))?;
        }
        Ok(())
    }

    /// Extracts the package name from a fully qualified class name.
    ///
    /// # Examples
    ///
    /// - `java/lang/String` -> `java/lang`
    /// - `com/example/MyClass` -> `com/example`
    /// - `MyClass` -> empty string (default package)
    #[must_use]
    pub fn package_from_class_name(class_name: &str) -> &str {
        class_name
            .rsplit_once('/')
            .map_or("", |(package, _)| package)
    }

    /// Impose equality of a reference type in two initiating loader namespaces without loading it.
    ///
    /// # Errors
    /// Returns a loading constraint violation if the name already denotes distinct definitions.
    pub fn constrain(&self, other: &Self, name: &JavaStr) -> Result<()> {
        self.bindings.constrain(&other.bindings, name)
    }

    /// Record the definition obtained by loading or delegating a binary class name.
    ///
    /// # Errors
    /// Returns a loading constraint violation if resolution would conflict with an earlier lookup.
    pub fn record_initiated(&self, class: &Arc<Class>) -> Result<()> {
        // Descriptor constraints name the innermost reference component of an array,
        // and hidden classes cannot be named in descriptors or participate in constraints.
        if class.is_array() || class.is_primitive() || class.is_hidden() {
            return Ok(());
        }
        self.bindings.record(class)
    }

    /// Cache a class in the class loader.
    fn cache_class(&self, class_name: JavaString, class: Arc<Class>) -> Result<(Arc<Class>, bool)> {
        if class.is_weak_hidden() {
            let mut weak_classes = self.weak_classes.write();
            if let Some(existing) = weak_classes.get(&*class_name).and_then(Weak::upgrade) {
                return Ok((existing, true));
            }
            weak_classes.insert(class_name, Arc::downgrade(&class));
            return Ok((class, false));
        }
        let mut classes = self.classes.write();
        // Check if the class was loaded while waiting for the lock.
        if let Some(class) = classes.get(&*class_name) {
            return Ok((class.clone(), true));
        }
        self.record_initiated(&class)?;
        let seq = u32::try_from(classes.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        class.set_load_sequence(seq);
        classes.insert(class_name, class.clone());
        Ok((class, false))
    }

    /// Create an array class.
    ///
    /// Array classes are created by the JVM, not loaded from class files. The array class is
    /// created in the same class loader as its component type.
    ///
    /// # Reference
    ///
    /// - [JVMS §5.3.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.3.3)
    async fn load_array_class(
        &self,
        name: &JavaStr,
        class_name: &str,
    ) -> Result<(Arc<Class>, bool)> {
        let base_descriptor = class_name.trim_start_matches('[');
        let dimensions = class_name.len() - base_descriptor.len();
        let base_name = base_descriptor
            .strip_prefix('L')
            .and_then(|name| name.strip_suffix(';'));
        let valid_base = if let Some(base_name) = base_name {
            !base_name.is_empty() && !base_name.contains(['[', ';'])
        } else {
            matches!(
                base_descriptor,
                "B" | "C" | "D" | "F" | "I" | "J" | "S" | "Z"
            )
        };
        if !(1..=255).contains(&dimensions) || !valid_base {
            return Err(ClassNotFound(class_name.to_string()));
        }

        // Resolve once through the initiating loader, then use the component's
        // defining cache. Probing every parent's array factory repeats failed
        // component lookups for classes defined only in a child.
        let array_base_class = match base_name {
            Some(base_name) => Some(self.load(&JavaStr::cow_from_str(base_name)).await?),
            None => None,
        };
        let defining_loader = self.array_defining_loader(array_base_class.as_ref())?;
        let defining_loader = defining_loader.as_deref().unwrap_or(self);
        let (class, loaded) = defining_loader.create_array_class(name, array_base_class)?;
        if std::ptr::eq(self, defining_loader) {
            return Ok((class, loaded));
        }
        let (class, raced) = self.cache_class(name.to_owned(), class)?;
        Ok((class, loaded || raced))
    }

    /// Get an array class from an already resolved component, without loading its name again.
    /// Only the defining loader caches the result; a component mirror does not establish an
    /// initiating-loader relationship with this loader.
    ///
    /// # Errors
    /// Returns an error for void components, invalid dimensions, or invalid class metadata.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn array_class(
        &self,
        component: &Arc<Class>,
        dimensions: usize,
    ) -> Result<Arc<Class>> {
        if dimensions == 0
            || dimensions > 255 - component.array_dimensions()
            || component.name() == "void"
        {
            return Err(InternalError(
                "Invalid array component or dimensions".to_string(),
            ));
        }
        let component_descriptor = Class::convert_to_descriptor(component.name());
        let mut descriptor = String::with_capacity(dimensions + component_descriptor.len());
        descriptor.extend(std::iter::repeat_n('[', dimensions));
        descriptor.push_str(&component_descriptor);
        let name = JavaStr::cow_from_str(&descriptor);
        let base = if component.is_array() {
            component.array_base_class().cloned()
        } else if component.is_primitive() {
            None
        } else {
            Some(component.clone())
        };
        let defining_loader = self.array_defining_loader(base.as_ref())?;
        let defining_loader = defining_loader.as_deref().unwrap_or(self);
        let (class, _) = defining_loader.create_array_class(&name, base)?;
        if dimensions == 1 {
            component.set_cached_array_class_1d(&class);
        }
        Ok(class)
    }

    /// Get an array's component definition, preserving its defining-loader identity.
    ///
    /// # Errors
    /// Returns an error if the component cannot be resolved.
    pub async fn array_component_class(&self, array: &Arc<Class>) -> Result<Option<Arc<Class>>> {
        let Some(name) = array.component_type() else {
            return Ok(None);
        };
        if let Some(base) = array.array_base_class() {
            let dimensions = array.array_dimensions() - 1;
            return Ok(Some(if dimensions == 0 {
                base.clone()
            } else {
                self.array_class(base, dimensions).await?
            }));
        }
        let loader = array.class_loader()?;
        let loader = loader.as_deref().unwrap_or(self);
        Ok(Some(loader.load(&JavaStr::cow_from_str(name)).await?))
    }

    fn array_defining_loader(&self, base: Option<&Arc<Class>>) -> Result<Option<Arc<Self>>> {
        if let Some(component) = base {
            return component.class_loader();
        }
        let mut bootstrap = self.parent_sync();
        while let Some(loader) = &bootstrap {
            let Some(parent) = loader.parent_sync() else {
                break;
            };
            bootstrap = Some(parent);
        }
        Ok(bootstrap)
    }

    fn create_array_class(
        &self,
        name: &JavaStr,
        array_base_class: Option<Arc<Class>>,
    ) -> Result<(Arc<Class>, bool)> {
        if let Some(class) = self.find_loaded_local_internal(name) {
            return Ok((class, true));
        }
        let mut class_file = ARRAY_CLASS_TEMPLATE
            .as_ref()
            .map_err(|error| InternalError(error.to_string()))?
            .clone();
        class_file
            .constant_pool
            .set(1, Constant::Utf8(Cow::Owned(name.to_owned())))?;
        let class = Class::from_array(Some(self.this.clone()), class_file, array_base_class)?;
        self.cache_class(name.to_owned(), class)
    }

    /// Register a class with the class loader.
    ///
    /// # Errors
    ///
    /// if the class cannot be registered.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn register(&self, class: Arc<Class>) -> Result<()> {
        let mut classes = self.classes.write();
        let class_name = JavaString::from(class.java_name());
        self.record_initiated(&class)?;
        classes.insert(class_name, class);
        Ok(())
    }

    /// Register all classes with the class loader.
    ///
    /// # Errors
    ///
    /// if the class cannot be registered.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn register_all<I>(&self, class: I) -> Result<()>
    where
        I: IntoIterator<Item = Arc<Class>>,
    {
        let mut classes = self.classes.write();
        for class in class {
            let class_name = JavaString::from(class.java_name());
            if let std::collections::hash_map::Entry::Vacant(entry) = classes.entry(class_name) {
                self.record_initiated(&class)?;
                entry.insert(class);
            }
        }
        Ok(())
    }

    /// Get the object for the class loader.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn object(&self) -> Option<Value> {
        if self.unloadable {
            let weak = self.weak_object.read().clone();
            return weak
                .and_then(|w| w.upgrade())
                .map(|obj| Value::Object(Some(obj)));
        }
        let object_guard = self.object.read();
        object_guard.as_ref().cloned()
    }

    /// Synchronously returns the raw `ObjectHeader` pointer of the Java `ClassLoader` mirror
    /// associated with this loader, if already bound and live.
    #[inline]
    #[must_use]
    pub fn object_header_sync(&self) -> Option<*mut ObjectHeader> {
        if self.unloadable {
            let ptr = self
                .weak_object
                .read()
                .as_ref()
                .map_or(std::ptr::null_mut(), GcObjectWeak::target_header_raw);
            return (!ptr.is_null()).then_some(ptr);
        }
        match self.object.read().as_ref() {
            Some(Value::Object(Some(obj))) => Some(obj.header_ptr()),
            _ => None,
        }
    }

    fn set_object_unloadable(&self, object: Option<&Value>) {
        let (new_header, new_weak) = match object {
            Some(Value::Object(Some(obj))) => {
                if let Some(gc) = obj.collector().upgrade() {
                    gc.shade_flat_header(obj.header_ptr());
                }
                (obj.header_ptr(), Some(obj.downgrade()))
            }
            _ => (std::ptr::null_mut(), None),
        };
        let old_weak = {
            let mut guard = self.weak_object.write();
            self.object_header.store(new_header, Ordering::Release);
            std::mem::replace(&mut *guard, new_weak)
        };
        if let Some(old) = old_weak {
            old.write_barrier_overwrite();
        }
    }

    /// Set the object for the class loader.
    #[expect(
        clippy::unused_async,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn set_object(&self, object: Option<Value>) {
        if self.unloadable {
            self.set_object_unloadable(object.as_ref());
            return;
        }
        let mut object_guard = self.object.write();
        let new_header = match &object {
            Some(Value::Object(Some(obj))) => obj.header_ptr(),
            _ => std::ptr::null_mut(),
        };
        self.object_header.store(new_header, Ordering::Release);
        *object_guard = object;
    }

    /// Get the module configuration for JPMS support.
    #[must_use]
    pub fn module_configuration(&self) -> Option<Arc<ResolvedConfiguration>> {
        let config_guard = self.module_configuration.read();
        config_guard.clone()
    }

    /// Set the module configuration for JPMS support.
    ///
    /// When set, the class loader will determine module names for loaded classes
    /// based on the package-to-module mapping in the configuration.
    pub fn set_module_configuration(&self, config: Option<Arc<ResolvedConfiguration>>) {
        let mut config_guard = self.module_configuration.write();
        *config_guard = config;
    }

    /// Reads and caches a system module descriptor for this class loader.
    ///
    /// # Errors
    ///
    /// Returns an error if the jimage or module descriptor cannot be read.
    pub async fn read_module_descriptor(
        &self,
        jimage_path: &Path,
        module_name: &str,
    ) -> crate::module::Result<ModuleDescriptor> {
        Arc::clone(&self.module_descriptor_cache)
            .read_descriptor(jimage_path, module_name)
            .await
    }

    /// Get all loaded classes.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn loaded_classes(&self) -> Vec<Arc<Class>> {
        let classes = self.classes.read();
        classes.values().cloned().collect()
    }

    /// Check whether a class with the given name has already been loaded (cached) by this
    /// classloader or any of its parents.
    ///
    /// Unlike [`load`](Self::load), this method never reads from disk or creates new classes.
    /// It only checks the in-memory caches.
    ///
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn find_loaded(&self, class_name: &JavaStr) -> Option<Arc<Class>> {
        let class_name_internal: Cow<'_, JavaStr> =
            if memchr::memchr(b'.', class_name.as_bytes()).is_none() {
                Cow::Borrowed(class_name)
            } else {
                let mut bytes = class_name.as_bytes().to_vec();
                for b in &mut bytes {
                    if *b == b'.' {
                        *b = b'/';
                    }
                }
                #[expect(unsafe_code)]
                // SAFETY: class_name is already valid MUTF-8 and replacing ASCII '.' with ASCII '/'
                // preserves MUTF-8 validity.
                Cow::Owned(unsafe { JavaString::from_mutf8_unchecked(bytes) })
            };
        let mut current = self.this.upgrade()?;
        loop {
            if let Some(class) = current.find_loaded_local_internal(&class_name_internal) {
                return Some(class);
            }
            current = current.parent_sync()?;
        }
    }

    /// Find a cached class in this loader only, without consulting native parents.
    /// Java loaders combine this with their initiating associations before applying
    /// their own delegation policy.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn find_loaded_local(&self, class_name: &JavaStr) -> Option<Arc<Class>> {
        let class_name_internal: Cow<'_, JavaStr> =
            if memchr::memchr(b'.', class_name.as_bytes()).is_none() {
                Cow::Borrowed(class_name)
            } else {
                let mut bytes = class_name.as_bytes().to_vec();
                for b in &mut bytes {
                    if *b == b'.' {
                        *b = b'/';
                    }
                }
                #[expect(unsafe_code)]
                // SAFETY: class_name is already valid MUTF-8 and replacing ASCII '.' with ASCII '/'
                // preserves MUTF-8 validity.
                Cow::Owned(unsafe { JavaString::from_mutf8_unchecked(bytes) })
            };

        self.find_loaded_local_internal(&class_name_internal)
    }

    /// Traverse the classloader hierarchy to find the bootstrap (root) classloader.
    ///
    /// # Errors
    ///
    /// Returns an error if the classloader has already been dropped.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async public ClassLoader API"
    )]
    pub async fn bootstrap(&self) -> Result<Arc<Self>> {
        let mut current = self.this.upgrade().ok_or_else(|| {
            InternalError("classloader self reference has already been dropped".to_string())
        })?;
        loop {
            match current.parent_sync() {
                Some(parent) => current = parent,
                None => return Ok(current),
            }
        }
    }
}

impl Clone for ClassLoader {
    /// Clone the class loader.
    fn clone(&self) -> Self {
        Self {
            this: self.this.clone(),
            bindings: self.bindings.clone(),
            name: self.name.clone(),
            loader_type: self.loader_type,
            class_path: self.class_path.clone(),
            extra_class_path: Arc::clone(&self.extra_class_path),
            parent: Arc::clone(&self.parent),
            classes: Arc::clone(&self.classes),
            weak_classes: Arc::clone(&self.weak_classes),
            unloadable: self.unloadable,
            unloaded: Arc::clone(&self.unloaded),
            object: Arc::clone(&self.object),
            weak_object: Arc::clone(&self.weak_object),
            object_header: Arc::clone(&self.object_header),
            module_configuration: Arc::clone(&self.module_configuration),
            module_descriptor_cache: Arc::clone(&self.module_descriptor_cache),
            java_class_file_major: AtomicU16::new(
                self.java_class_file_major.load(Ordering::Acquire),
            ),
            cds_prebuilt: self.cds_prebuilt.clone(),
        }
    }
}

impl Display for ClassLoader {
    /// Display the class loader.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}={}", self.name, self.class_path)?;
        Ok(())
    }
}

/// Implement equality for class loaders.
impl PartialEq for ClassLoader {
    /// Compare class loaders by name.
    fn eq(&self, other: &Self) -> bool {
        match (self.this.upgrade(), other.this.upgrade()) {
            (Some(self_loader), Some(other_loader)) => Arc::ptr_eq(&self_loader, &other_loader),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Value;
    use std::path::PathBuf;

    #[tokio::test]
    async fn test_new() {
        let name = "test";
        let class_path = ClassPath::from(&["."]);
        let class_loader = ClassLoader::new(name, class_path);
        assert_eq!(name, class_loader.name());
        assert_eq!(None, class_loader.loader_type());
        assert_eq!(&ClassPath::from(&["."]), class_loader.class_path());
        assert!(class_loader.parent().await.is_none());
    }

    #[tokio::test]
    async fn test_is_default_system_module_matches_full_jpms_resolution() -> Result<()> {
        let (java_home, _java_version, class_loader) =
            crate::runtime::default_class_loader().await?;
        let jimage_path = java_home.join("lib").join("modules");
        if !jimage_path.is_file() {
            return Ok(());
        }
        let finder = crate::module::SystemModuleFinder::new_sync(&jimage_path)
            .map_err(|e| crate::Error::ArchiveError(e.to_string()))?;
        let all_modules: Vec<String> = crate::module::ModuleFinder::find_all(&finder)
            .into_iter()
            .map(|r| r.name().to_owned())
            .collect();
        let mut root_modules = vec!["java.base".to_owned()];
        for r in crate::module::ModuleFinder::find_all(&finder) {
            if !r.name().starts_with("jdk.incubator.")
                && r.descriptor().exports.iter().any(|e| e.targets.is_none())
                && !root_modules.contains(&r.name().to_owned())
            {
                root_modules.push(r.name().to_owned());
            }
        }
        let mut chain = crate::module::ModuleFinderChain::new();
        chain.add(Box::new(finder));
        let full = crate::module::Resolver::new()
            .resolve(&root_modules, &chain)
            .map_err(|e| crate::Error::ArchiveError(e.to_string()))?;

        // Every module in `lib/modules` must match `full.get(name).is_some()` identically.
        for name in &all_modules {
            let expected = full.get(name).is_some();
            let actual = class_loader
                .module_descriptor_cache
                .is_default_system_module(&jimage_path, name);
            assert_eq!(
                actual, expected,
                "is_default_system_module mismatch for system module {name}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_new_builtin() {
        let class_path = ClassPath::from(&["."]);
        for (loader_type, name) in [
            (ClassLoaderType::Bootstrap, "bootstrap"),
            (ClassLoaderType::Platform, "platform"),
            (ClassLoaderType::System, "app"),
        ] {
            let class_loader = ClassLoader::new_builtin(loader_type, class_path.clone());
            assert_eq!(name, class_loader.name());
            assert_eq!(Some(loader_type), class_loader.loader_type());
        }
    }

    #[test]
    fn test_equality() {
        let class_path = ClassPath::from(&["."]);
        let class_loader = ClassLoader::new("test", class_path);
        let class_loader2 = class_loader.clone();
        assert_eq!(class_loader, class_loader2);
    }

    #[test]
    fn test_inequality() {
        let class_path1 = ClassPath::from(&["."]);
        let class_loader1 = ClassLoader::new("test1", class_path1);
        let class_path2 = ClassPath::from(&["."]);
        let class_loader2 = ClassLoader::new("test2", class_path2);
        assert_ne!(class_loader1, class_loader2);
    }

    #[tokio::test]
    async fn test_set_parent() {
        let class_path1 = ClassPath::from(&["."]);
        let class_loader1 = ClassLoader::new("test1", class_path1);
        let class_path2 = ClassPath::from(&["."]);
        let class_loader2 = ClassLoader::new("test2", class_path2);
        class_loader2.set_parent(Some(class_loader1.clone())).await;
        assert_eq!(
            "test1",
            class_loader2.parent().await.expect("parent").name()
        );
        class_loader2.set_parent(None).await;
        assert_eq!(None, class_loader2.parent().await);
    }

    #[tokio::test]
    async fn test_load_class() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::from(&[classes_directory]);
        let class_loader = ClassLoader::new("test", class_path);
        let class_name = "HelloWorld";
        let class = class_loader
            .load(JavaStr::try_from_str(class_name)?)
            .await?;
        assert_eq!(class_name, class.name());
        assert_eq!(None, class.class_file().code_source_url);

        // Load the same class again to test caching
        let class = class_loader
            .load(JavaStr::try_from_str(class_name)?)
            .await?;
        assert_eq!(class_name, class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_load_class_more_than_once() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::from(&[classes_directory]);
        let class_loader = ClassLoader::new("test", class_path);
        let class_name = "Simple";

        // Set a static value on the class to test class caching
        let expected_value = Value::Int(21);
        let class = &mut class_loader
            .load(JavaStr::try_from_str(class_name)?)
            .await?;
        class.set_static_value("ANSWER", expected_value.clone())?;

        // Load the same class again and verify that the static value is still set
        let class = class_loader
            .load(JavaStr::try_from_str(class_name)?)
            .await?;
        let value = class.static_value("ANSWER")?;
        assert_eq!(expected_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_class_parent() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::from(&[classes_directory]);
        let boot_class_loader = ClassLoader::new("test", class_path);
        let foo_class_path = ClassPath::from(&["foo"]);
        let class_loader = ClassLoader::new("test", foo_class_path);
        class_loader.set_parent(Some(boot_class_loader)).await;

        let class = class_loader
            .load(JavaStr::try_from_str("HelloWorld")?)
            .await?;
        assert_eq!("HelloWorld", class.name());
        assert_eq!(None, class.class_file().code_source_url);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_child_class_code_source() -> Result<()> {
        let classes_directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("classes");
        let classes_jar = classes_directory.join("classes.jar");

        for source in [classes_directory, classes_jar] {
            let class_path = ClassPath::from(&[source]);
            let expected_code_source = class_path.read_class("HelloWorld").await?.code_source_url;
            assert!(expected_code_source.is_some());

            let parent =
                ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
            let child = ClassLoader::new_builtin(ClassLoaderType::System, class_path);
            child.set_parent(Some(parent)).await;

            let class = child.load(JavaStr::try_from_str("HelloWorld")?).await?;
            assert_eq!(expected_code_source, class.class_file().code_source_url);
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn appended_class_path_entries_preserve_resource_and_class_search_order() -> Result<()> {
        let base = tempfile::tempdir()?;
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let bytes = include_bytes!("../../classes/HelloWorld.class");
        std::fs::write(base.path().join("common.txt"), b"base")?;
        std::fs::write(first.path().join("common.txt"), b"first")?;
        std::fs::write(first.path().join("appended.txt"), b"first")?;
        std::fs::write(second.path().join("appended.txt"), b"second")?;
        std::fs::write(second.path().join("HelloWorld.class"), bytes)?;

        let loader = ClassLoader::new("system", ClassPath::from(&[base.path()]));
        assert_eq!(
            loader.read_resource_bytes(None, "appended.txt").await?,
            None
        );
        let snapshot = loader.as_ref().clone();
        loader.append_class_path_entry(ClassPathEntry::new(first.path()));
        let second_entry = ClassPathEntry::new(second.path());
        let code_source = ClassPath::code_source_url_for_entry(&second_entry);
        snapshot.append_class_path_entry(second_entry);

        assert_eq!(
            snapshot
                .read_resource_bytes(None, "common.txt")
                .await?
                .as_deref(),
            Some(b"base".as_slice())
        );
        assert_eq!(
            loader
                .read_resource_bytes(None, "appended.txt")
                .await?
                .as_deref(),
            Some(b"first".as_slice())
        );
        assert_eq!(loader.read_resource_bytes(None, "absent.txt").await?, None);
        assert_eq!(
            snapshot.read_class_bytes("HelloWorld").await?,
            (bytes.to_vec(), None)
        );
        let bootstrap =
            ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
        loader.set_parent(Some(bootstrap)).await;
        assert_eq!(
            snapshot.read_class_bytes("HelloWorld").await?,
            (bytes.to_vec(), code_source)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_load_order() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::from(&[classes_directory]);
        let parent_loader = ClassLoader::new("parent", class_path.clone());
        let child_loader = ClassLoader::new("child", class_path.clone());
        child_loader.set_parent(Some(parent_loader.clone())).await;

        // Load the class in the parent loader
        let parent_class = parent_loader
            .load(JavaStr::try_from_str("HelloWorld")?)
            .await?;

        // Register a distinct array definition in the child under the same name.
        let fake_class_name = "[LHelloWorld;";
        let parent_array = parent_loader
            .load(JavaStr::try_from_str(fake_class_name)?)
            .await?;
        let fake_class = Class::from_array(
            Some(Arc::downgrade(&child_loader)),
            parent_array.class_file().clone(),
            Some(parent_class),
        )?;
        child_loader.register(fake_class.clone()).await?;

        // Load the class from the child loader; should delegate to parent for HelloWorld
        // but return the registered class for [LHelloWorld;
        let loaded_class = child_loader
            .load(JavaStr::try_from_str("[LHelloWorld;")?)
            .await?;

        // Verify that the loaded class is the one from the child loader, not the parent
        assert!(Arc::ptr_eq(&fake_class, &loaded_class));
        assert!(!Arc::ptr_eq(&parent_array, &loaded_class));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_class_not_found() {
        let class_path = ClassPath::from(&["."]);
        let class_loader = ClassLoader::new("test", class_path);
        let result = class_loader
            .load(JavaStr::try_from_str("Foo").expect("valid class name"))
            .await;
        assert!(matches!(result, Err(ClassNotFound(_))));
    }

    #[tokio::test]
    async fn test_hidden_array_names_and_identity() -> Result<()> {
        let parent = ClassLoader::new("parent", ClassPath::new(Vec::new()));
        let loader = ClassLoader::new("child", ClassPath::new(Vec::new()));
        loader.set_parent(Some(parent.clone())).await;

        for suffix in [42, 43] {
            let mut constant_pool = ConstantPool::new();
            let this_class = constant_pool.add_class("example/Generated+0xbar")?;
            let class_file = ClassFile {
                constant_pool,
                this_class,
                ..Default::default()
            };
            let hidden = Class::from_hidden(Some(Arc::downgrade(&loader)), class_file, suffix)?;
            loader.register(hidden.clone()).await?;

            for dimensions in [1, 2] {
                let prefix = "[".repeat(dimensions);
                let internal = [prefix.as_str(), "L", hidden.name(), ";"].concat();
                let public = [prefix.as_str(), "L", &hidden.public_name(), ";"].concat();
                let array = loader.load(&JavaStr::cow_from_str(&internal)).await?;
                let cached = loader.load(array.java_name()).await?;
                assert!(Arc::ptr_eq(&array, &cached));
                assert_eq!(array.name(), internal);
                assert_eq!(array.public_name(), public);
                assert!(!array.is_hidden());
                assert!(array.verify_cached().is_ok());
                assert_eq!(array.class_loader()?, Some(loader.clone()));
                // Public hidden names belong to mirrors, not symbolic lookup.
                assert!(loader.load(&JavaStr::cow_from_str(&public)).await.is_err());
                assert!(
                    parent
                        .find_loaded(&JavaStr::cow_from_str(&internal))
                        .await
                        .is_none()
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_parent_registration_replacement_remains_visible() -> Result<()> {
        let parent = ClassLoader::new("parent", ClassPath::new(Vec::new()));
        let child = ClassLoader::new("child", ClassPath::new(Vec::new()));
        child.set_parent(Some(parent.clone())).await;
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("Generated")?;
        let file = ClassFile {
            constant_pool: pool,
            this_class,
            ..Default::default()
        };
        let first = Class::from(Some(Arc::downgrade(&parent)), file.clone())?;
        parent.register(first.clone()).await?;
        assert!(Arc::ptr_eq(&first, &child.load(first.java_name()).await?));
        // Legacy anonymous method-handle classes may reuse a registration name.
        let replacement = Class::from(Some(Arc::downgrade(&parent)), file)?;
        parent.register(replacement.clone()).await?;
        assert!(Arc::ptr_eq(
            &replacement,
            &child.load(replacement.java_name()).await?
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_invalid_array_descriptors() -> Result<()> {
        let loader = ClassLoader::new("test", ClassPath::new(Vec::new()));
        for descriptor in ["[", "[[V", "[[X", "[[I;", "[[L;", "[[", "[Lfoo;;"] {
            assert!(matches!(
                loader.load(&JavaStr::cow_from_str(descriptor)).await,
                Err(ClassNotFound(_))
            ));
        }
        let too_deep = ["[".repeat(256).as_str(), "I"].concat();
        assert!(
            loader
                .load(&JavaStr::cow_from_str(&too_deep))
                .await
                .is_err()
        );
        let deepest = ["[".repeat(255).as_str(), "I"].concat();
        assert!(
            loader
                .load(&JavaStr::cow_from_str(&deepest))
                .await?
                .is_array()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_array_from_resolved_sibling_component() -> Result<()> {
        let initiating = ClassLoader::new("initiating", ClassPath::new(Vec::new()));
        let mut arrays = Vec::new();
        for name in ["first", "second"] {
            let defining = ClassLoader::new(name, ClassPath::new(Vec::new()));
            let mut constant_pool = ConstantPool::new();
            let this_class = constant_pool.add_class("example/Element")?;
            let component = Class::from(
                Some(Arc::downgrade(&defining)),
                ClassFile {
                    constant_pool,
                    this_class,
                    ..Default::default()
                },
            )?;
            // The component need not be discoverable by name in either loader.
            let array = initiating.array_class(&component, 1).await?;
            assert!(Arc::ptr_eq(
                array.array_base_class().expect("base"),
                &component
            ));
            assert_eq!(array.class_loader()?, Some(defining.clone()));
            assert!(Arc::ptr_eq(
                &array,
                &defining.load(array.java_name()).await?
            ));
            assert!(Arc::ptr_eq(
                &array,
                &initiating.array_class(&component, 1).await?
            ));
            assert!(initiating.find_loaded(array.java_name()).await.is_none());
            assert!(defining.find_loaded(component.java_name()).await.is_none());

            let matrix = initiating.array_class(&component, 2).await?;
            assert!(Arc::ptr_eq(
                &matrix,
                &initiating.array_class(&array, 1).await?
            ));
            assert!(Arc::ptr_eq(
                &array,
                &initiating
                    .array_component_class(&matrix)
                    .await?
                    .expect("component")
            ));
            assert!(Arc::ptr_eq(
                &component,
                &initiating
                    .array_component_class(&array)
                    .await?
                    .expect("component")
            ));
            arrays.push(array);
        }
        let first = arrays.first().expect("first array");
        let second = arrays.last().expect("second array");
        assert_eq!(first.name(), second.name());
        assert!(!Arc::ptr_eq(first, second));
        Ok(())
    }

    #[tokio::test]
    async fn test_hidden_array_uses_defining_loader_cache() -> Result<()> {
        let bootstrap =
            ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
        let app = ClassLoader::new_builtin(ClassLoaderType::System, ClassPath::new(Vec::new()));
        app.set_parent(Some(bootstrap.clone())).await;
        let sibling = ClassLoader::new("sibling", ClassPath::new(Vec::new()));
        sibling.set_parent(Some(bootstrap.clone())).await;

        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class("example/BootstrapHidden")?;
        let hidden = Class::from_hidden(
            Some(Arc::downgrade(&bootstrap)),
            ClassFile {
                constant_pool,
                this_class,
                ..Default::default()
            },
            42,
        )?;
        // Native hidden-class definition registers with the VM's top-level loader,
        // while the class retains its bootstrap defining-loader metadata.
        app.register(hidden.clone()).await?;
        sibling.register(hidden.clone()).await?;
        assert!(bootstrap.find_loaded(hidden.java_name()).await.is_none());

        for dimensions in [1, 2] {
            let prefix = "[".repeat(dimensions);
            let descriptor = [prefix.as_str(), "L", hidden.name(), ";"].concat();
            let name = JavaStr::cow_from_str(&descriptor);
            let array = app.load(&name).await?;
            assert_eq!(array.class_loader()?, Some(bootstrap.clone()));
            assert!(
                bootstrap
                    .find_loaded(&name)
                    .await
                    .is_some_and(|cached| Arc::ptr_eq(&array, &cached))
            );
            assert!(Arc::ptr_eq(&array, &app.load(&name).await?));
            assert!(Arc::ptr_eq(&array, &sibling.load(&name).await?));
            assert_eq!(
                array.public_name(),
                [prefix.as_str(), "L", &hidden.public_name(), ";"].concat()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ordinary_hidden_like_array_names() -> Result<()> {
        let loader = ClassLoader::new("test", ClassPath::new(Vec::new()));
        for name in [
            "example/Generated+0xbar",
            "example/Generated+0x000000000000002a",
            "ordinary/0x000000000000002a",
        ] {
            let mut constant_pool = ConstantPool::new();
            let this_class = constant_pool.add_class(name)?;
            let class_file = ClassFile {
                constant_pool,
                this_class,
                ..Default::default()
            };
            let class = Class::from(Some(Arc::downgrade(&loader)), class_file)?;
            assert!(!class.is_hidden());
            assert_eq!(class.public_name(), name.replace('/', "."));
            loader.register(class).await?;

            for dimensions in [1, 2] {
                let descriptor = ["[".repeat(dimensions).as_str(), "L", name, ";"].concat();
                let array = loader.load(&JavaStr::cow_from_str(&descriptor)).await?;
                assert!(!array.is_hidden());
                assert_eq!(array.public_name(), descriptor.replace('/', "."));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ordinary_internal_name_is_not_a_hidden_alias() -> Result<()> {
        let loader = ClassLoader::new("test", ClassPath::new(Vec::new()));
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("ordinary")?;
        let hidden = Class::from_hidden(
            Some(Arc::downgrade(&loader)),
            ClassFile {
                constant_pool: pool,
                this_class,
                ..Default::default()
            },
            42,
        )?;
        loader.register(hidden.clone()).await?;

        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("ordinary/0x000000000000002a")?;
        let ordinary = Class::from(
            Some(Arc::downgrade(&loader)),
            ClassFile {
                constant_pool: pool,
                this_class,
                ..Default::default()
            },
        )?;
        loader.register(ordinary.clone()).await?;
        assert_eq!(ordinary.name(), hidden.public_name());

        for class in [&ordinary, &hidden] {
            let resolved = loader.load(class.java_name()).await?;
            assert!(Arc::ptr_eq(class, &resolved));
            let descriptor = ["[L", class.name(), ";"].concat();
            let array = loader.load(&JavaStr::cow_from_str(&descriptor)).await?;
            assert_eq!(
                array.public_name(),
                ["[L", &class.public_name(), ";"].concat()
            );
            let component = loader
                .load(&JavaStr::cow_from_str(array.array_base_element_type()))
                .await?;
            assert!(Arc::ptr_eq(class, &component));
        }
        Ok(())
    }

    #[test]
    fn test_to_string() {
        let class_path = ClassPath::from(&["."]);
        let class_loader = ClassLoader::new("test", class_path);
        assert_eq!("test=.", class_loader.to_string());
    }

    #[tokio::test]
    async fn test_to_string_parent() {
        let class_path1 = ClassPath::from(&["."]);
        let class_loader1 = ClassLoader::new("test1", class_path1);
        let class_path2 = ClassPath::from(&["."]);
        let class_loader2 = ClassLoader::new("test2", class_path2);
        class_loader2.set_parent(Some(class_loader1)).await;
        // Note: Display implementation no longer shows parent chain due to async limitations
        assert_eq!("test2=.", class_loader2.to_string());
    }

    #[tokio::test]
    async fn test_clone() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let class_path = ClassPath::from(&[classes_jar]);
        let class_loader = ClassLoader::new("test", class_path);
        let class_name = "HelloWorld";
        let _class = class_loader
            .load(JavaStr::try_from_str(class_name)?)
            .await?;
        let clone = class_loader.clone();
        assert_eq!(class_loader, clone);
        assert_eq!(class_loader.class_path(), clone.class_path());
        let original_parent = class_loader.parent().await;
        let clone_parent = clone.parent().await;
        assert_eq!(original_parent.is_some(), clone_parent.is_some());
        assert_eq!(
            class_loader.classes.read().len(),
            clone.classes.read().len()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_module_configuration() -> Result<()> {
        use crate::module::ResolvedConfiguration;
        use ahash::AHashMap;
        use std::collections::BTreeMap;

        // Create a module configuration with a package-to-module mapping
        let mut package_to_module = AHashMap::default();
        package_to_module.insert("test/pkg".to_string(), "test.module".to_string());

        let config = ResolvedConfiguration::new(
            BTreeMap::new(),
            package_to_module,
            AHashMap::default(),
            AHashMap::default(),
        );

        let class_path = ClassPath::from(&["."]);
        let class_loader = ClassLoader::new("test", class_path);

        // Verify no module configuration initially
        assert!(class_loader.module_configuration().is_none());

        // Set module configuration
        class_loader.set_module_configuration(Some(Arc::new(config)));

        // Verify configuration is set
        assert!(class_loader.module_configuration().is_some());

        Ok(())
    }

    #[test]
    fn test_module_descriptor_cache_lifecycle() {
        let class_loader = ClassLoader::new("test", ClassPath::from(&["."]));
        let descriptor_cache = Arc::downgrade(&class_loader.module_descriptor_cache);

        assert!(descriptor_cache.upgrade().is_some());
        drop(class_loader);
        assert!(descriptor_cache.upgrade().is_none());
    }

    #[test]
    fn test_package_from_class_name() {
        assert_eq!(
            ClassLoader::package_from_class_name("java/lang/String"),
            "java/lang"
        );
        assert_eq!(
            ClassLoader::package_from_class_name("com/example/MyClass"),
            "com/example"
        );
        assert_eq!(ClassLoader::package_from_class_name("MyClass"), "");
        assert_eq!(ClassLoader::package_from_class_name("a/b/c/D"), "a/b/c");
    }

    #[test]
    fn test_record_initiated_ignores_hidden_classes() -> Result<()> {
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("HiddenTarget")?;
        let class_file = ClassFile {
            constant_pool: pool,
            this_class,
            ..Default::default()
        };
        let loader = ClassLoader::new("test", ClassPath::from(&["."]));
        let hidden = Class::from_hidden(Some(Arc::downgrade(&loader)), class_file, 1)?;
        loader.record_initiated(&hidden)?;
        assert!(loader.bindings.is_empty());
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    #[tokio::test]
    async fn test_class_loader_edges_parent_major_arrays_object_and_jfr_checks() -> Result<()> {
        use crate::GcObject;
        use ristretto_classfile::BaseType;
        use ristretto_gc::GarbageCollector;

        let gc = GarbageCollector::new();
        let parent = ClassLoader::new("parent", ClassPath::new(Vec::new()));
        parent.set_java_class_file_major(65);
        let child = ClassLoader::new_custom("child", ClassPath::new(Vec::new()));
        child.set_parent(Some(parent.clone())).await;

        // java_class_file_major traverses up to parent when local is 0, and returns 0 when unset.
        assert_eq!(child.java_class_file_major().await, 65);
        let standalone = ClassLoader::new("alone", ClassPath::new(Vec::new()));
        assert_eq!(standalone.java_class_file_major().await, 0);

        // set_object + weak_object + overwrite barrier + prune_weak_classes.
        let o1 = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let o2 = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        assert!(child.weak_object().is_none());
        child.set_object(Some(o1)).await;
        assert!(child.weak_object().is_some());
        child.set_object(Some(o2)).await;
        child.set_object(None).await;
        assert!(child.weak_object().is_none());
        child.prune_weak_classes_chain();

        // array_class invalid dimensions (0 and 256) and array_component_class on non-array.
        let mut cp = ConstantPool::new();
        let idx = cp.add_class("SimpleElem")?;
        let elem = Class::from(
            Some(Arc::downgrade(&child)),
            ClassFile {
                constant_pool: cp,
                this_class: idx,
                ..Default::default()
            },
        )?;
        assert!(child.array_class(&elem, 0).await.is_err());
        assert!(child.array_class(&elem, 256).await.is_err());
        assert!(child.array_component_class(&elem).await?.is_none());

        // is_jfr_event_superclass returns false for definitely-not-event and unknown superclasses.
        assert!(!child.is_jfr_event_superclass("java/lang/Object").await);
        assert!(
            !child
                .is_jfr_event_superclass("com/example/NonExistent")
                .await
        );

        // code_source_url ending in '/' returns None from signed jar lookup.
        assert!(
            child
                .signed_jar_path_for_code_source("file:///tmp/dir/")
                .await
                .is_none()
        );

        // Load a class using dotted name normalization (`pkg.DottedDemo` -> `pkg/DottedDemo`) via Memory entry.
        let mut mcp = ConstantPool::new();
        let m_idx = mcp.add_class("pkg/DottedDemo")?;
        let m_cf = ClassFile {
            constant_pool: mcp,
            this_class: m_idx,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        m_cf.to_bytes(&mut bytes)?;
        let mem = crate::Memory::new("mem-entry");
        mem.add_class(&bytes).await?;
        let mem_loader = ClassLoader::new("mem", ClassPath::new(vec![ClassPathEntry::Memory(mem)]));
        let loaded = mem_loader
            .load(JavaStr::try_from_str("pkg.DottedDemo")?)
            .await?;
        assert_eq!(loaded.name(), "pkg/DottedDemo");
        // Dotted lookup in find_loaded_or_delegated_sync, find_loaded, and find_loaded_local.
        let child_of_mem = ClassLoader::new("child-mem", ClassPath::new(Vec::new()));
        child_of_mem.set_parent(Some(mem_loader.clone())).await;
        assert!(
            child_of_mem
                .find_loaded_or_delegated_sync(JavaStr::try_from_str("pkg.DottedDemo")?)
                .is_some()
        );
        assert!(
            child_of_mem
                .find_loaded_or_delegated_sync(JavaStr::try_from_str("[I")?)
                .is_none()
        );
        assert!(
            mem_loader
                .find_loaded_local(JavaStr::try_from_str("pkg.DottedDemo")?)
                .await
                .is_some()
        );
        assert!(
            child_of_mem
                .find_loaded(JavaStr::try_from_str("pkg.DottedDemo")?)
                .await
                .is_some()
        );

        // is_jfr_event_superclass chain peeking through class_path & extra_class_path + cycle guard.
        let make_sub_bytes = |name: &str, sup: &str| -> Result<Vec<u8>> {
            let mut c = ConstantPool::new();
            let this_c = c.add_class(name)?;
            let sup_c = c.add_class(sup)?;
            let cf = ClassFile {
                constant_pool: c,
                this_class: this_c,
                super_class: sup_c,
                ..Default::default()
            };
            let mut out = Vec::new();
            cf.to_bytes(&mut out)?;
            Ok(out)
        };
        let jfr_mem = crate::Memory::new("jfr-mem");
        jfr_mem
            .add_class(&make_sub_bytes("demo/MidEvent", "jdk/jfr/Event")?)
            .await?;
        jfr_mem
            .add_class(&make_sub_bytes("demo/SubEvent", "demo/MidEvent")?)
            .await?;
        jfr_mem
            .add_class(&make_sub_bytes("demo/SelfCycle", "demo/SelfCycle")?)
            .await?;
        let jfr_loader = ClassLoader::new("jfr", ClassPath::new(Vec::new()));
        jfr_loader.append_class_path_entry(ClassPathEntry::Memory(jfr_mem));
        assert!(jfr_loader.is_jfr_event_superclass("jdk/jfr/Event").await);
        assert!(jfr_loader.is_jfr_event_superclass("demo/SubEvent").await);
        assert!(!jfr_loader.is_jfr_event_superclass("demo/SelfCycle").await);

        // Clone, Display, PartialEq, and read_module_descriptor.
        let cloned: ClassLoader = (*mem_loader).clone();
        assert_eq!(cloned, *mem_loader);
        assert!(format!("{cloned}").contains("mem="));
        let (java_home, _, sys_loader) = crate::runtime::default_class_loader().await?;
        let jimage_path = java_home.join("lib").join("modules");
        if jimage_path.is_file() {
            let desc = sys_loader
                .read_module_descriptor(&jimage_path, "java.base")
                .await
                .expect("java.base descriptor");
            assert_eq!(desc.name, "java.base");
        }
        Ok(())
    }
}
