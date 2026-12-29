//! Per-instruction linkage results for invokedynamic (JVMS §5.4.3.6).
use crate::local_variables::FrameValue;
use crate::{Error, JavaError, Result, Thread};
use ahash::AHashSet;
use dashmap::DashMap;
use ristretto_classfile::{CONSTRUCTOR_NAME, JavaString};
use ristretto_classloader::{Class, ClassHeapValue, FlatFieldKind, Method, Object, Value};
use ristretto_gc::{GarbageCollector, ObjectHeader};
use ristretto_types::Assignable;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Unique identifier for an invokedynamic call site
#[derive(Clone)]
pub struct CallSiteKey {
    /// Retain the defining class so identities cannot be reused while a site is cached.
    pub class: Arc<Class>,
    method: Arc<Method>,
    /// Raw JVM bytecode byte offset (`bci`) matching `Frame::program_counter()` and `fast_jit`.
    bci: usize,
}

impl fmt::Debug for CallSiteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallSiteKey")
            .field("class", &self.class.name())
            .field("method", &self.method.name())
            .field("bci", &self.bci)
            .finish()
    }
}

impl CallSiteKey {
    /// Create a new call site key from `(class, method, bci)`, where `bci` is the raw JVM
    /// bytecode byte offset (matching `Frame::program_counter()`).
    pub fn new(class: Arc<Class>, method: Arc<Method>, bci: usize) -> Self {
        Self { class, method, bci }
    }
}

impl PartialEq for CallSiteKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.class, &other.class)
            && Arc::ptr_eq(&self.method, &other.method)
            && self.bci == other.bci
    }
}

impl Eq for CallSiteKey {}

impl Hash for CallSiteKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.class), state);
        std::ptr::hash(Arc::as_ptr(&self.method), state);
        self.bci.hash(state);
    }
}

/// The JVM retains the error class and message for a failed indy instruction. The
/// original throwable (including its cause) escapes the first resolution attempt.
#[derive(Debug)]
struct LinkageFailure {
    class_name: JavaString,
    message: ClassHeapValue,
}

impl LinkageFailure {
    async fn replay(&self, thread: &Thread) -> Result<Value> {
        let message = self.message.to_value().unwrap_or(Value::Object(None));
        let (descriptor, mut arguments) = if message.is_null() {
            ("()V", vec![])
        } else {
            ("(Ljava/lang/String;)V", vec![message])
        };
        // Repeated linkage errors are recreated by the VM's bootstrap loader.
        let loader = thread.vm()?.class_loader().read().await.clone();
        let class = loader
            .bootstrap()
            .await?
            .load(&self.class_name)
            .await
            .map_err(|error| match error {
                ristretto_classloader::Error::ClassNotFound(name) => {
                    Error::from(JavaError::NoClassDefFoundError(name))
                }
                error => error.into(),
            })?;
        let constructor = class.method(CONSTRUCTOR_NAME, descriptor).ok_or_else(|| {
            JavaError::NoSuchMethodError(format!("{}.<init>{descriptor}", class.name()))
        })?;
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let throwable =
            Value::try_from_object_async(gc, Object::new_in_async(gc, class.clone()).await?)
                .await?;
        arguments.insert(0, throwable.clone());
        Box::pin(thread.execute(&class, &constructor, &arguments)).await?;
        Err(Error::Throwable(throwable))
    }
}

/// Pre-decoded field-store step for a trivial `java.lang.Object`-subclass constructor:
/// `aload_0; invokespecial Object.<init>()V; (aload_0; <load param>; putfield f;)* return`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TrivialCtorFieldStore {
    /// Index into the `invokedynamic` call-site argument list (`0..param_count`).
    pub(crate) param_index: u16,
    /// Byte offset of the instance field within the flat Immix object layout.
    pub(crate) byte_offset: u32,
    /// Storage kind of the flat instance field (including sub-int narrowing / reference barrier).
    pub(crate) kind: FlatFieldKind,
    /// True if the target field is declared `volatile`.
    pub(crate) is_volatile: bool,
}

/// Cached link-time execution plan for a frozen `ConstantCallSite` targeting a
/// `DirectMethodHandle$Constructor`.
#[derive(Debug)]
pub(crate) struct DirectConstructorPlan {
    pub(crate) target_class: Arc<Class>,
    pub(crate) ctor_method: Arc<Method>,
    pub(crate) type_id: u32,
    pub(crate) alloc_size: u32,
    pub(crate) param_count: u16,
    pub(crate) freeze_final_fields: bool,
    /// Present when `<init>` is a pure `Object`-subclass field initializer with no calls,
    /// branches, or exception handlers, enabling zero-frame in-loop construction in `reg_vm`.
    pub(crate) trivial_stores: Option<Arc<[TrivialCtorFieldStore]>>,
}

/// Resolved payload stored inside a [`CallSiteCache`] entry.
#[derive(Debug)]
enum LinkedCallSite {
    /// Standard Java `java.lang.invoke.CallSite` object.
    JavaCallSite(ClassHeapValue),
    /// Frozen standard `java.lang.invoke.ConstantCallSite` whose target is a pure 0-arg constant
    /// `BoundMethodHandle` (`constant_*` / `identity_*`), caching both the `CallSite` and its
    /// immutable constant return value for zero-adapter dispatch in the interpreter, Register VM,
    /// and Fast-JIT.
    ConstantValue {
        call_site: ClassHeapValue,
        value: ClassHeapValue,
    },
    /// Frozen standard `java.lang.invoke.ConstantCallSite` whose target is a
    /// `DirectMethodHandle$Constructor` allocating a non-unloadable concrete class and running its
    /// verified `<init>` constructor.
    DirectConstructor {
        call_site: ClassHeapValue,
        plan: Arc<DirectConstructorPlan>,
    },
}

/// Resolved result returned to `invokedynamic` callers (interpreter and Fast-JIT).
#[derive(Clone, Debug)]
pub(crate) enum ResolvedCallSite {
    /// Standard Java `java.lang.invoke.CallSite` object.
    JavaCallSite(Value),
    /// Frozen `ConstantCallSite` paired with its pre-extracted immutable constant return value.
    ConstantValue { call_site: Value, value: Value },
    /// Frozen `ConstantCallSite` paired with its validated direct constructor execution plan.
    DirectConstructor {
        call_site: Value,
        plan: Arc<DirectConstructorPlan>,
    },
}

type SiteEntry = OnceLock<Result<LinkedCallSite, LinkageFailure>>;

#[derive(Debug)]
pub struct CallSiteCache {
    states: DashMap<CallSiteKey, Arc<SiteEntry>, ahash::RandomState>,
    /// Secondary index mapping `class_ptr -> site entries` for O(1) Full GC `trace_for_class`.
    states_by_class: DashMap<usize, Vec<Arc<SiteEntry>>, ahash::RandomState>,
    /// Secondary index containing only unloadable-class site entries for O(unloadable) Young GC.
    unloadable_states: DashMap<usize, Vec<Arc<SiteEntry>>, ahash::RandomState>,
    /// Per-class cached `MethodHandles.Lookup` (`IMPL_LOOKUP.in(cls)`) keyed by `Arc::as_ptr(cls)`.
    /// Stores a `Weak<Class>` identity witness to prevent ABA reuse if a class drops outside GC unloading.
    lookups: DashMap<usize, (std::sync::Weak<Class>, bool, ClassHeapValue), ahash::RandomState>,
    /// Cached immutable `MethodType` singletons for descriptors using only primitives and
    /// unconditionally exported public `java.base` classes.
    bootstrap_method_types: DashMap<String, Value, ahash::RandomState>,
    /// Cached immutable `REF_invokeStatic` `MethodHandle`s for public non-`@CallerSensitive`
    /// bootstrap methods in `java/lang/invoke` and `java/lang/runtime`.
    bootstrap_method_handles: DashMap<(String, String, String), Value, ahash::RandomState>,
    unloadable_count: AtomicUsize,
}

impl Default for CallSiteCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CallSiteCache {
    pub fn new() -> Self {
        Self {
            states: DashMap::with_hasher_and_shard_amount(ahash::RandomState::new(), 16),
            states_by_class: DashMap::with_hasher_and_shard_amount(ahash::RandomState::new(), 16),
            unloadable_states: DashMap::with_hasher_and_shard_amount(ahash::RandomState::new(), 16),
            lookups: DashMap::with_hasher_and_shard_amount(ahash::RandomState::new(), 16),
            bootstrap_method_types: DashMap::with_hasher_and_shard_amount(
                ahash::RandomState::new(),
                16,
            ),
            bootstrap_method_handles: DashMap::with_hasher_and_shard_amount(
                ahash::RandomState::new(),
                16,
            ),
            unloadable_count: AtomicUsize::new(0),
        }
    }

    /// Publish a single `CallSite` object outcome.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by CallSiteCache unit tests")
    )]
    pub async fn resolve_with_cache<F, Fut>(
        &self,
        thread: &Thread,
        key: CallSiteKey,
        resolver: F,
    ) -> Result<Value>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value>>,
    {
        match self
            .resolve_site_with_cache(thread, key, || async {
                Ok(ResolvedCallSite::JavaCallSite(resolver().await?))
            })
            .await?
        {
            ResolvedCallSite::JavaCallSite(site)
            | ResolvedCallSite::ConstantValue {
                call_site: site, ..
            }
            | ResolvedCallSite::DirectConstructor {
                call_site: site, ..
            } => Ok(site),
        }
    }

    /// Publish a single outcome. Bootstrap code can re-enter the same instruction or
    /// synchronize with a concurrent bootstrap, so execute it outside the cache lock.
    pub(crate) async fn resolve_site_with_cache<F, Fut>(
        &self,
        thread: &Thread,
        key: CallSiteKey,
        resolver: F,
    ) -> Result<ResolvedCallSite>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ResolvedCallSite>>,
    {
        let unrooted = key.class.is_unloadable();
        let class_ptr = Arc::as_ptr(&key.class) as usize;
        let (entry, inserted) = match self.states.entry(key) {
            dashmap::mapref::entry::Entry::Occupied(occ) => (occ.get().clone(), false),
            dashmap::mapref::entry::Entry::Vacant(vac) => {
                if unrooted {
                    self.unloadable_count.fetch_add(1, Ordering::Release);
                }
                (vac.insert(Arc::default()).clone(), true)
            }
        };
        if inserted {
            self.states_by_class
                .entry(class_ptr)
                .or_default()
                .push(entry.clone());
            if unrooted {
                self.unloadable_states
                    .entry(class_ptr)
                    .or_default()
                    .push(entry.clone());
            }
        }
        if entry.get().is_none() {
            match resolver().await {
                Ok(outcome) => {
                    let stored = match outcome {
                        ResolvedCallSite::JavaCallSite(site) => {
                            LinkedCallSite::JavaCallSite(ClassHeapValue::from_value(unrooted, site))
                        }
                        ResolvedCallSite::ConstantValue { call_site, value } => {
                            LinkedCallSite::ConstantValue {
                                call_site: ClassHeapValue::from_value(unrooted, call_site),
                                value: ClassHeapValue::from_value(unrooted, value),
                            }
                        }
                        ResolvedCallSite::DirectConstructor { call_site, plan } => {
                            LinkedCallSite::DirectConstructor {
                                call_site: ClassHeapValue::from_value(unrooted, call_site),
                                plan,
                            }
                        }
                    };
                    let _ = entry.set(Ok(stored));
                }
                Err(error) => {
                    let throwable =
                        crate::instruction::convert_error_to_throwable(thread, error).await?;
                    let class = throwable.as_object_ref()?.class().clone();
                    if !thread
                        .class("java/lang/LinkageError")
                        .await?
                        .is_assignable_from(thread, &class)
                        .await?
                    {
                        return Err(Error::Throwable(throwable));
                    }
                    let message = throwable.as_object_ref()?.value("detailMessage")?;
                    let stored_message = ClassHeapValue::from_value(unrooted, message);
                    if entry
                        .set(Err(LinkageFailure {
                            class_name: class.java_name().to_owned(),
                            message: stored_message,
                        }))
                        .is_ok()
                    {
                        return Err(Error::Throwable(throwable));
                    }
                }
            }
        }
        Self::published(&entry, thread).await
    }

    /// Lock-free / synchronous fast lookup for an already-linked frozen `ConstantCallSite`
    /// constant value (used by `reg_vm` `RegOp::IndyConstFast` to avoid exiting to async).
    ///
    /// `bci` is the raw JVM bytecode byte offset matching `Frame::program_counter()`.
    pub(crate) fn get_constant_frame_value_sync(
        &self,
        gc: &GarbageCollector,
        class: &Arc<Class>,
        method: &Arc<Method>,
        bci: usize,
    ) -> Option<FrameValue> {
        let key = CallSiteKey::new(Arc::clone(class), Arc::clone(method), bci);
        let stored_val = {
            let entry = self.states.get(&key)?;
            let outcome = entry.value().get()?;
            match outcome {
                Ok(LinkedCallSite::ConstantValue { value, .. }) => value.clone(),
                _ => return None,
            }
        };
        let value = stored_val.to_value()?;
        let fv = FrameValue::from_value(&value);
        if let FrameValue::Object(href) = fv
            && !href.is_null()
        {
            gc.shade_flat_header(href.0);
        }
        Some(fv)
    }

    /// Synchronous fast lookup for an already-linked frozen `ConstantCallSite` targeting a
    /// `DirectMethodHandle$Constructor` (used by `reg_vm` `RegOp::IndyConstructFast`).
    ///
    /// `bci` is the raw JVM bytecode byte offset matching `Frame::program_counter()`.
    pub(crate) fn get_direct_constructor_sync(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        bci: usize,
    ) -> Option<Arc<DirectConstructorPlan>> {
        let key = CallSiteKey::new(Arc::clone(class), Arc::clone(method), bci);
        let entry = self.states.get(&key)?;
        match entry.value().get()? {
            Ok(LinkedCallSite::DirectConstructor { plan, .. }) => Some(Arc::clone(plan)),
            _ => None,
        }
    }

    async fn published(entry: &SiteEntry, thread: &Thread) -> Result<ResolvedCallSite> {
        match entry
            .get()
            .ok_or_else(|| Error::InternalError("Missing invokedynamic linkage result".into()))?
        {
            Ok(LinkedCallSite::JavaCallSite(site)) => site
                .to_value()
                .map(ResolvedCallSite::JavaCallSite)
                .ok_or_else(|| Error::InternalError("Collected invokedynamic call site".into())),
            Ok(LinkedCallSite::ConstantValue { call_site, value }) => {
                let call_site = call_site.to_value().ok_or_else(|| {
                    Error::InternalError("Collected invokedynamic call site".into())
                })?;
                let value = value.to_value().ok_or_else(|| {
                    Error::InternalError("Collected invokedynamic constant value".into())
                })?;
                Ok(ResolvedCallSite::ConstantValue { call_site, value })
            }
            Ok(LinkedCallSite::DirectConstructor { call_site, plan }) => {
                let call_site = call_site.to_value().ok_or_else(|| {
                    Error::InternalError("Collected invokedynamic call site".into())
                })?;
                Ok(ResolvedCallSite::DirectConstructor {
                    call_site,
                    plan: Arc::clone(plan),
                })
            }
            Err(error) => error
                .replay(thread)
                .await
                .map(ResolvedCallSite::JavaCallSite),
        }
    }

    fn visit_entry(entry: &SiteEntry, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        if let Some(outcome) = entry.get() {
            match outcome {
                Ok(
                    LinkedCallSite::JavaCallSite(site)
                    | LinkedCallSite::DirectConstructor {
                        call_site: site, ..
                    },
                ) => {
                    let hdr = site.raw_header();
                    if !hdr.is_null() {
                        visit(hdr);
                    }
                }
                Ok(LinkedCallSite::ConstantValue { call_site, value }) => {
                    let cs_hdr = call_site.raw_header();
                    if !cs_hdr.is_null() {
                        visit(cs_hdr);
                    }
                    let val_hdr = value.raw_header();
                    if !val_hdr.is_null() {
                        visit(val_hdr);
                    }
                }
                Err(failure) => {
                    let hdr = failure.message.raw_header();
                    if !hdr.is_null() {
                        visit(hdr);
                    }
                }
            }
        }
    }

    /// Looks up a previously cached `MethodHandles.Lookup` for `class`.
    pub(crate) fn get_lookup(&self, class: &Arc<Class>) -> Option<Value> {
        let key = Arc::as_ptr(class) as usize;
        // Clone `ClassHeapValue` and drop the DashMap shard guard BEFORE calling `.to_value()`,
        // which acquires `gc.reference_processing_lock()` (preventing lock-order inversion with
        // GC `trace_for_class` -> `self.lookups.get`).
        let stored = {
            let entry = self.lookups.get(&key)?;
            let (weak, _, val) = entry.value();
            if weak.as_ptr() != Arc::as_ptr(class) || weak.strong_count() == 0 {
                return None;
            }
            val.clone()
        };
        stored.to_value()
    }

    /// Caches an immutable `MethodHandles.Lookup` for `class` (GC-safe for unloadable classes).
    pub(crate) fn insert_lookup(&self, class: &Arc<Class>, lookup: Value) {
        let key = Arc::as_ptr(class) as usize;
        let unrooted = class.is_unloadable();
        // Construct `ClassHeapValue` BEFORE acquiring the DashMap shard write guard so
        // `FlatWeak::new` (`weak_slots` lock) is never called while holding a shard lock.
        let stored = ClassHeapValue::from_value(unrooted, lookup);
        let weak = Arc::downgrade(class);
        match self.lookups.entry(key) {
            dashmap::mapref::entry::Entry::Vacant(vac) => {
                if unrooted {
                    self.unloadable_count.fetch_add(1, Ordering::Release);
                }
                vac.insert((weak, unrooted, stored));
            }
            dashmap::mapref::entry::Entry::Occupied(mut occ) => {
                let (old_weak, old_unrooted, _) = occ.get();
                if old_weak.strong_count() == 0 {
                    let was_unrooted = *old_unrooted;
                    occ.insert((weak, unrooted, stored));
                    if unrooted && !was_unrooted {
                        self.unloadable_count.fetch_add(1, Ordering::Release);
                    } else if !unrooted && was_unrooted {
                        self.unloadable_count.fetch_sub(1, Ordering::Release);
                    }
                }
            }
        }
    }

    /// Looks up a cached bootstrap-only `MethodType` by descriptor.
    pub(crate) fn get_bootstrap_method_type(&self, descriptor: &str) -> Option<Value> {
        self.bootstrap_method_types
            .get(descriptor)
            .map(|e| e.value().clone())
    }

    /// Caches a permanent bootstrap-only `MethodType` by descriptor.
    pub(crate) fn insert_bootstrap_method_type(&self, descriptor: String, method_type: Value) {
        self.bootstrap_method_types
            .entry(descriptor)
            .or_insert(method_type);
    }

    /// Looks up a cached immutable public static bootstrap `MethodHandle`.
    pub(crate) fn get_bootstrap_method_handle(
        &self,
        owner: &str,
        name: &str,
        descriptor: &str,
    ) -> Option<Value> {
        // Check emptiness first to avoid allocating lookup keys before any handle is cached.
        if self.bootstrap_method_handles.is_empty() {
            return None;
        }
        self.bootstrap_method_handles
            .get(&(owner.to_owned(), name.to_owned(), descriptor.to_owned()))
            .map(|e| e.value().clone())
    }

    /// Caches an immutable public static bootstrap `MethodHandle`.
    pub(crate) fn insert_bootstrap_method_handle(
        &self,
        owner: String,
        name: String,
        descriptor: String,
        handle: Value,
    ) {
        self.bootstrap_method_handles
            .entry((owner, name, descriptor))
            .or_insert(handle);
    }

    /// Traces all unrooted `CallSite` entries owned by unloadable classes during Young GC.
    pub(crate) fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        if self.unloadable_count.load(Ordering::Acquire) == 0 {
            return;
        }
        for entry in &self.unloadable_states {
            for site in entry.value() {
                Self::visit_entry(site, visit);
            }
        }
        for entry in &self.lookups {
            if entry.value().1 {
                let hdr = entry.value().2.raw_header();
                if !hdr.is_null() {
                    visit(hdr);
                }
            }
        }
    }

    /// Traces all unrooted `CallSite` entries owned by `class_ptr` during Full GC marking in O(1).
    pub(crate) fn trace_for_class(
        &self,
        class_ptr: usize,
        visit: &mut dyn FnMut(*mut ObjectHeader),
    ) {
        if self.unloadable_count.load(Ordering::Acquire) == 0 {
            return;
        }
        if let Some(entries) = self.states_by_class.get(&class_ptr) {
            for site in entries.value() {
                Self::visit_entry(site, visit);
            }
        }
        if let Some(entry) = self.lookups.get(&class_ptr)
            && entry.value().1
        {
            let hdr = entry.value().2.raw_header();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
    }

    /// Removes all cached call sites belonging to unloaded classes.
    pub(crate) fn prune_unloaded_classes(&self, unloaded_class_ptrs: &AHashSet<usize>) {
        if self.unloadable_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut removed_unloadable = 0usize;
        self.states.retain(|key, entry| {
            let class_ptr = Arc::as_ptr(&key.class) as usize;
            let target_unloaded = matches!(
                entry.get(),
                Some(Ok(LinkedCallSite::DirectConstructor { plan, .. }))
                    if unloaded_class_ptrs.contains(&(Arc::as_ptr(&plan.target_class) as usize))
            );
            if unloaded_class_ptrs.contains(&class_ptr) || target_unloaded {
                if key.class.is_unloadable() {
                    removed_unloadable += 1;
                }
                false
            } else {
                true
            }
        });
        for &class_ptr in unloaded_class_ptrs {
            self.states_by_class.remove(&class_ptr);
            self.unloadable_states.remove(&class_ptr);
        }
        self.lookups.retain(|class_ptr, (weak, unrooted, _)| {
            if unloaded_class_ptrs.contains(class_ptr) || weak.strong_count() == 0 {
                if *unrooted {
                    removed_unloadable += 1;
                }
                false
            } else {
                true
            }
        });
        if removed_unloadable > 0 {
            self.unloadable_count
                .fetch_sub(removed_unloadable, Ordering::Release);
        }
    }

    /// Clear all cached call sites
    pub fn clear(&self) {
        self.states.clear();
        self.states_by_class.clear();
        self.unloadable_states.clear();
        self.lookups.clear();
        self.bootstrap_method_types.clear();
        self.bootstrap_method_handles.clear();
        self.unloadable_count.store(0, Ordering::Release);
    }

    /// Get the number of cached call sites
    pub fn len(&self) -> usize {
        self.states.len()
    }

    /// Check if the cache is empty
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_class() -> Result<Arc<Class>> {
        let mut constant_pool = ristretto_classfile::ConstantPool::new();
        let this_class = constant_pool.add_class("TestClass")?;
        Ok(Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool,
                this_class,
                ..Default::default()
            },
        )?)
    }

    #[tokio::test]
    async fn test_same_named_definitions_have_separate_call_sites() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let method = thread
            .class("java/lang/Object")
            .await?
            .try_get_method("<init>", "()V")?;
        let cache = CallSiteCache::new();
        let first = CallSiteKey::new(test_class()?, method.clone(), 42);
        let second = CallSiteKey::new(test_class()?, method.clone(), 42);
        assert_eq!(first.class.name(), second.class.name());
        assert_ne!(first, second);
        cache
            .resolve_with_cache(&thread, first.clone(), || async { Ok(Value::Int(1)) })
            .await?;
        let result = cache
            .resolve_with_cache(&thread, second, || async { Ok(Value::Int(2)) })
            .await?;
        assert_eq!(result, Value::Int(2));
        let cached = cache
            .resolve_with_cache(&thread, first, || async { Ok(Value::Int(3)) })
            .await?;
        assert_eq!(cached, Value::Int(1));
        Ok(())
    }

    #[tokio::test]
    async fn test_call_site_cache_basic_resolution() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let method = thread
            .class("java/lang/Object")
            .await?
            .try_get_method("<init>", "()V")?;
        let cache = CallSiteCache::new();
        let key = CallSiteKey::new(test_class()?, method.clone(), 42);
        let expected_value = Value::Object(None);

        let result = cache
            .resolve_with_cache(&thread, key.clone(), || async {
                Ok(expected_value.clone())
            })
            .await?;

        assert_eq!(result, expected_value);
        Ok(())
    }

    #[tokio::test]
    async fn test_call_site_cache_concurrent_resolution() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let method = thread
            .class("java/lang/Object")
            .await?
            .try_get_method("<init>", "()V")?;
        let cache = CallSiteCache::new();
        let key = CallSiteKey::new(test_class()?, method, 42);
        let barrier = tokio::sync::Barrier::new(2);
        let attempt = |value| {
            let barrier = &barrier;
            move || async move {
                barrier.wait().await;
                Ok(Value::Int(value))
            }
        };
        let (first, second) = tokio::join!(
            cache.resolve_with_cache(&thread, key.clone(), attempt(1)),
            cache.resolve_with_cache(&thread, key, attempt(2)),
        );
        let winner = first?;
        assert!(matches!(winner, Value::Int(1 | 2)));
        assert_eq!(winner, second?);
        Ok(())
    }

    #[tokio::test]
    async fn test_call_site_cache_returns_cached_result() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let method = thread
            .class("java/lang/Object")
            .await?
            .try_get_method("<init>", "()V")?;
        let cache = CallSiteCache::new();
        let key = CallSiteKey::new(test_class()?, method.clone(), 42);
        let expected_value = Value::Object(None);

        // First resolution
        let result1 = cache
            .resolve_with_cache(&thread, key.clone(), || async {
                Ok(expected_value.clone())
            })
            .await?;

        // Second resolution should return cached result
        let result2 = cache
            .resolve_with_cache(&thread, key, || async {
                panic!("Resolver should not be called for cached result")
            })
            .await?;

        assert_eq!(result1, result2);
        Ok(())
    }

    #[tokio::test]
    async fn test_call_site_cache_gc_tracing_and_pruning_for_unloadable_class() -> Result<()> {
        use ristretto_classloader::{ClassLoader, ClassPath};

        let (vm, thread) = crate::test::thread().await?;
        let object_class = thread.class("java/lang/Object").await?;
        let method = object_class.try_get_method("<init>", "()V")?;
        let loader = ClassLoader::new_custom("custom-callsite-loader", ClassPath::from(&[""]));

        let mut constant_pool = ristretto_classfile::ConstantPool::new();
        let this_class = constant_pool.add_class("UnloadableCaller")?;
        let unloadable_class = Class::from(
            Some(Arc::downgrade(&loader)),
            ristretto_classfile::ClassFile {
                constant_pool,
                this_class,
                ..Default::default()
            },
        )?;
        assert!(unloadable_class.is_unloadable());
        let class_ptr = Arc::as_ptr(&unloadable_class) as usize;

        let cache = CallSiteCache::new();
        // Empty fast-path checks.
        let mut visited = Vec::new();
        cache.trace_all_for_young(&mut |h| visited.push(h));
        cache.trace_for_class(class_ptr, &mut |h| visited.push(h));
        cache.prune_unloaded_classes(&AHashSet::from_iter([class_ptr]));
        assert_eq!(visited, Vec::new());

        // Non-unloadable entry.
        let non_unloadable_key = CallSiteKey::new(test_class()?, method.clone(), 1);
        cache
            .resolve_with_cache(&thread, non_unloadable_key, || async { Ok(Value::Int(7)) })
            .await?;

        // Ok object entry on unloadable class.
        let site_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let ok_key = CallSiteKey::new(unloadable_class.clone(), method.clone(), 2);
        cache
            .resolve_with_cache(&thread, ok_key, || async { Ok(site_obj.clone()) })
            .await?;

        // Linkage failure entry on unloadable class.
        let err_key = CallSiteKey::new(unloadable_class.clone(), method, 3);
        let err_res = cache
            .resolve_with_cache(&thread, err_key.clone(), || async {
                Err(JavaError::BootstrapMethodError("boom".to_string()).into())
            })
            .await;
        assert!(err_res.is_err());
        let replay_res = cache
            .resolve_with_cache(&thread, err_key, || async {
                panic!("should replay cached linkage failure")
            })
            .await;
        assert!(replay_res.is_err());

        // Trace young + trace_for_class.
        cache.trace_all_for_young(&mut |h| visited.push(h));
        assert_eq!(visited.len(), 2);
        visited.clear();
        cache.trace_for_class(class_ptr, &mut |h| visited.push(h));
        assert_eq!(visited.len(), 2);

        // Prune unloaded class.
        let mut unloaded = AHashSet::new();
        unloaded.insert(class_ptr);
        cache.prune_unloaded_classes(&unloaded);
        assert_eq!(cache.len(), 1);
        let _ = (vm, loader, site_obj);
        Ok(())
    }

    #[tokio::test]
    async fn test_lookup_cache_unloadable_tracing_and_aba_witness() -> Result<()> {
        use ristretto_classloader::{ClassLoader, ClassPath};

        let (vm, thread) = crate::test::thread().await?;
        let loader = ClassLoader::new_custom("custom-lookup-loader", ClassPath::from(&[""]));
        let mut constant_pool = ristretto_classfile::ConstantPool::new();
        let this_class = constant_pool.add_class("UnloadableLookupHost")?;
        let unloadable = Class::from(
            Some(Arc::downgrade(&loader)),
            ristretto_classfile::ClassFile {
                constant_pool,
                this_class,
                ..Default::default()
            },
        )?;
        let class_ptr = Arc::as_ptr(&unloadable) as usize;
        let lookup_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;

        let cache = CallSiteCache::new();
        cache.insert_lookup(&unloadable, lookup_obj.clone());
        assert!(cache.get_lookup(&unloadable).is_some());

        // GC tracing visits the cached lookup for unloadable classes.
        let mut young_visited = Vec::new();
        cache.trace_all_for_young(&mut |h| young_visited.push(h));
        assert_eq!(young_visited.len(), 1);

        let mut class_visited = Vec::new();
        cache.trace_for_class(class_ptr, &mut |h| class_visited.push(h));
        assert_eq!(class_visited.len(), 1);

        // Dropping the class invalidates its `Weak<Class>` witness so pruning removes it even
        // when `unloaded_class_ptrs` is empty (preventing stale ABA lookup reuse).
        drop(unloadable);
        cache.prune_unloaded_classes(&AHashSet::new());
        assert!(cache.lookups.is_empty());
        assert_eq!(cache.unloadable_count.load(Ordering::Acquire), 0);

        // Permanent class lookup + bootstrap method type + clear().
        let obj_cls = thread.class("java/lang/Object").await?;
        cache.insert_lookup(&obj_cls, lookup_obj.clone());
        assert!(cache.get_lookup(&obj_cls).is_some());
        cache.insert_bootstrap_method_type("()V".to_owned(), lookup_obj.clone());
        assert!(cache.get_bootstrap_method_type("()V").is_some());
        cache.clear();
        assert!(cache.get_lookup(&obj_cls).is_none());
        assert!(cache.get_bootstrap_method_type("()V").is_none());
        assert!(cache.is_empty());

        let _ = (vm, loader, lookup_obj);
        Ok(())
    }

    #[tokio::test]
    async fn test_call_site_key_debug_default_replay_and_visit_variants() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let method = obj_cls.try_get_method("toString", "()Ljava/lang/String;")?;
        let key = CallSiteKey::new(obj_cls.clone(), method.clone(), 7);
        let debug_str = format!("{key:?}");
        assert!(debug_str.contains("CallSiteKey"));

        let cache = CallSiteCache::default();
        assert!(cache.is_empty());

        // LinkageFailure::replay with null message and missing class
        let fail_null = LinkageFailure {
            class_name: JavaString::from("java/lang/BootstrapMethodError"),
            message: ClassHeapValue::from_value(false, Value::Object(None)),
        };
        assert!(matches!(
            fail_null.replay(&thread).await,
            Err(Error::Throwable(_))
        ));

        let fail_missing = LinkageFailure {
            class_name: JavaString::from("com/no/SuchThrowableClass"),
            message: ClassHeapValue::from_value(false, Value::Object(None)),
        };
        assert!(fail_missing.replay(&thread).await.is_err());

        // visit_entry across DirectConstructor and ConstantValue variants
        let obj_val = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let cs_val = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let mut visited = 0usize;
        let const_entry: SiteEntry = OnceLock::new();
        let _ = const_entry.set(Ok(LinkedCallSite::ConstantValue {
            call_site: ClassHeapValue::from_value(false, cs_val.clone()),
            value: ClassHeapValue::from_value(false, obj_val.clone()),
        }));
        CallSiteCache::visit_entry(&const_entry, &mut |_| visited += 1);
        assert_eq!(visited, 2);

        let plan = Arc::new(DirectConstructorPlan {
            target_class: obj_cls.clone(),
            ctor_method: obj_cls.try_get_method("<init>", "()V")?,
            type_id: 0,
            alloc_size: 0,
            param_count: 0,
            freeze_final_fields: false,
            trivial_stores: None,
        });
        let ctor_entry: SiteEntry = OnceLock::new();
        let _ = ctor_entry.set(Ok(LinkedCallSite::DirectConstructor {
            call_site: ClassHeapValue::from_value(false, cs_val),
            plan,
        }));
        let mut ctor_visited = 0usize;
        CallSiteCache::visit_entry(&ctor_entry, &mut |_| ctor_visited += 1);
        assert_eq!(ctor_visited, 1);

        // `published()` across ConstantValue, DirectConstructor, and empty entry error.
        let empty_entry: SiteEntry = OnceLock::new();
        assert!(
            CallSiteCache::published(&empty_entry, &thread)
                .await
                .is_err()
        );
        assert!(matches!(
            CallSiteCache::published(&const_entry, &thread).await,
            Ok(ResolvedCallSite::ConstantValue { .. })
        ));
        assert!(matches!(
            CallSiteCache::published(&ctor_entry, &thread).await,
            Ok(ResolvedCallSite::DirectConstructor { .. })
        ));

        // `insert_lookup` stale-Weak ABA replacement when an existing key's Weak<Class> is dead!
        let mut cp = ristretto_classfile::ConstantPool::new();
        let this_c = cp.add_class("DeadLookupCls")?;
        let dead_cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: cp,
                this_class: this_c,
                ..Default::default()
            },
        )?;
        let dead_weak = Arc::downgrade(&dead_cls);
        drop(dead_cls);
        let obj_ptr = Arc::as_ptr(&obj_cls) as usize;
        // Pre-seed dead Weak entry under `obj_ptr`, then call `insert_lookup(&obj_cls, ...)`!
        cache.lookups.insert(
            obj_ptr,
            (
                dead_weak,
                true,
                ClassHeapValue::from_value(true, obj_val.clone()),
            ),
        );
        cache.unloadable_count.store(1, Ordering::Release);
        cache.insert_lookup(&obj_cls, obj_val.clone());
        assert!(cache.get_lookup(&obj_cls).is_some());
        assert_eq!(cache.unloadable_count.load(Ordering::Acquire), 0);

        let _ = (vm, obj_val);
        Ok(())
    }
}
