use crate::thread::Thread;
use crate::{JavaObject, Result};
use ahash::AHashMap;
use portable_atomic::{AtomicU64, Ordering as PortableOrdering};
use ristretto_classfile::{JavaStr, JavaString};
use ristretto_classloader::{GcObjectWeak, Value};
use ristretto_gc::ReferenceKind;
use ristretto_gc::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Periodic opportunistic sweep cadence for pruning cleared weak entries between Full GCs.
const PRUNE_INTERVAL: usize = 1024;

/// A thread-safe, GC-collected string interning pool (`String.intern()`).
///
/// Entries hold weak references ([`GcObjectWeak`]) to managed `java.lang.String` objects so
/// unreachable interned strings can be reclaimed by GC while live interned strings preserve
/// exact `==` reference identity via SATB-safe weak upgrades.
#[derive(Debug)]
pub struct StringPool {
    strings: RwLock<AHashMap<JavaString, GcObjectWeak>>,
    inserts_since_prune: AtomicUsize,
    last_pruned_cycle: AtomicU64,
}

impl StringPool {
    /// Creates a new empty string pool.
    #[must_use]
    pub fn new() -> Self {
        Self {
            strings: RwLock::new(AHashMap::default()),
            inserts_since_prune: AtomicUsize::new(0),
            last_pruned_cycle: AtomicU64::new(0),
        }
    }

    /// Looks up a live interned string without holding `self.strings` across `GcObjectWeak::upgrade`.
    pub(crate) fn lookup_live_object(
        &self,
        key: &JavaStr,
    ) -> Option<ristretto_classloader::GcObject> {
        let weak = self.strings.read().get(key).cloned()?;
        weak.upgrade()
    }

    pub(crate) fn lookup_live(&self, key: &JavaStr) -> Option<Value> {
        self.lookup_live_object(key)
            .map(|obj| Value::Object(Some(obj)))
    }

    /// Synchronously interns a live Java `String` candidate under `key`, returning the existing
    /// canonical pooled instance (with zero allocations) or publishing `candidate` itself into the
    /// pool so `String.intern()` avoids both async dispatch and duplicate string allocation.
    pub(crate) fn try_intern_borrowed_sync(
        &self,
        key: &JavaStr,
        candidate: ristretto_classloader::BorrowedObject<'_>,
    ) -> Option<ristretto_classloader::GcObject> {
        if let Some(live) = self.lookup_live_object(key) {
            return Some(live);
        }
        let value = Value::Object(Some(candidate.to_gc_object()));
        match self.insert_or_get_live(key.to_java_string(), value) {
            Value::Object(Some(obj)) => Some(obj),
            _ => None,
        }
    }

    /// Synchronously resolves or interns a constant-pool `JavaStr` directly in the current
    /// thread's TLAB without leaving the interpreter sync loop or boxing an async future.
    ///
    /// Returns `None` if `java.lang.String` is not yet initialized, the string exceeds the TLAB
    /// fast-path limit, or the current thread's TLAB needs a refill (caller falls back to async).
    pub(crate) fn try_intern_java_str_sync(
        &self,
        vm: &crate::VM,
        string: &JavaStr,
    ) -> Option<Value> {
        if let Some(live) = self.lookup_live(string) {
            return Some(live);
        }
        let str_class = if let Some(cached) = vm.cached_string_class() {
            cached
        } else {
            let cls = vm
                .root_class_loader()
                .find_loaded_local_sync(JavaStr::try_from_str("java/lang/String").ok()?)?;
            if !cls.is_initialized().ok()? {
                return None;
            }
            vm.cache_string_class(cls);
            vm.cached_string_class()?
        };
        let value = vm.string_factory().try_create_java_str_tlab(
            str_class,
            vm.garbage_collector(),
            string,
        )?;
        Some(self.insert_or_get_live(string.to_java_string(), value))
    }

    /// Publishes a newly allocated string object into the pool, returning any concurrently
    /// inserted live entry for the same key so `==` identity is preserved under races.
    fn insert_or_get_live(&self, key: JavaString, value: Value) -> Value {
        let Value::Object(Some(obj)) = &value else {
            return value;
        };
        let mut pending = Some((key, GcObjectWeak::new(obj, ReferenceKind::Weak)));
        loop {
            let existing = {
                let mut strings = self.strings.write();
                let lookup_key = pending.as_ref().map(|(k, _)| k);
                match lookup_key.and_then(|k| strings.get(k)) {
                    Some(existing) if !existing.target_header_raw().is_null() => {
                        Some(existing.clone())
                    }
                    _ => {
                        if let Some((k, w)) = pending.take() {
                            strings.insert(k, w);
                        }
                        None
                    }
                }
            };
            let Some(existing) = existing else {
                let count = self.inserts_since_prune.fetch_add(1, Ordering::Relaxed) + 1;
                if count.is_multiple_of(PRUNE_INTERVAL)
                    && let Some(gc) = obj.collector().upgrade()
                {
                    let cycle = gc.cycle_count();
                    if cycle != self.last_pruned_cycle.load(PortableOrdering::Relaxed) {
                        self.last_pruned_cycle
                            .store(cycle, PortableOrdering::Relaxed);
                        self.prune_cleared();
                    }
                }
                return value;
            };
            if let Some(live) = existing.upgrade() {
                return Value::Object(Some(live));
            }
            // Existing entry was cleared between the lock check and `upgrade()`; retry insertion.
        }
    }

    /// Interns a Java string from MUTF-8 bytes, preserving lone surrogates losslessly.
    ///
    /// This is the preferred method for interning constant pool string values, as it
    /// converts MUTF-8 directly to Java's internal UTF-16 representation without going
    /// through standard UTF-8 (which would replace lone surrogates with U+FFFD).
    pub async fn intern_java_str(&self, thread: &Thread, string: &JavaStr) -> Result<Value> {
        if let Some(live) = self.lookup_live(string) {
            return Ok(live);
        }
        let value = string.to_object(thread).await?;
        let key = string.to_java_string();
        Ok(self.insert_or_get_live(key, value))
    }

    /// Interns a Rust `&str` into the pool.
    ///
    /// Borrows the lookup key when UTF-8 and MUTF-8 are identical, allocating only
    /// for a new entry or when null/supplementary characters require conversion.
    pub async fn intern(&self, thread: &Thread, string: &str) -> Result<Value> {
        let java_string = JavaStr::cow_from_str(string);
        if let Some(live) = self.lookup_live(java_string.as_ref()) {
            return Ok(live);
        }
        let value = string.to_object(thread).await?;
        let key = java_string.into_owned();
        Ok(self.insert_or_get_live(key, value))
    }

    /// Removes all entries whose weak `java.lang.String` reference has been cleared by GC.
    pub fn prune_cleared(&self) {
        let mut strings = self.strings.write();
        strings.retain(|_, weak| !weak.target_header_raw().is_null());
    }

    /// Returns the current number of entries stored in the pool (for tests and diagnostics).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.strings.read().len()
    }
}

impl Default for StringPool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test::thread;

    #[tokio::test]
    async fn test_string_pool() -> Result<()> {
        let (_givm, thread) = thread().await?;
        let string_pool = StringPool::new();
        for input in ["", "Hello", "caf\u{e9}", "\u{100}", "a\0b", "\u{1f600}"] {
            let value1 = string_pool.intern(&thread, input).await?;
            let value2 = string_pool.intern(&thread, input).await?;
            let java_string = JavaString::from(input);
            let value3 = string_pool.intern_java_str(&thread, &java_string).await?;
            assert_same_string(&value1, &value2);
            assert_same_string(&value1, &value3);
            assert_eq!(input, value1.as_string()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_string_pool_java_str() -> Result<()> {
        let (_givm, thread) = thread().await?;
        let string_pool = StringPool::new();
        for input in ["", "Hello", "caf\u{e9}", "\u{100}", "a\0b", "\u{1f600}"] {
            let js = JavaString::from(input);
            let value1 = string_pool.intern_java_str(&thread, &js).await?;
            let value2 = string_pool.intern_java_str(&thread, &js).await?;
            let value3 = string_pool.intern(&thread, input).await?;
            assert_same_string(&value1, &value2);
            assert_same_string(&value1, &value3);
            assert_eq!(input, value1.as_string()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_string_pool_reclaims_unreachable_interned_strings() -> Result<()> {
        let (vm, thread) = thread().await?;
        let string_pool = StringPool::new();
        let kept = string_pool.intern(&thread, "kept-live-interned").await?;

        let mut weaks = Vec::new();
        for idx in 0..16 {
            let text = format!("ephemeral-intern-{idx}");
            let first = string_pool.intern(&thread, &text).await?;
            let second = string_pool.intern(&thread, &text).await?;
            assert_same_string(&first, &second);
            let Value::Object(Some(obj)) = &first else {
                panic!("expected Java String object");
            };
            weaks.push(GcObjectWeak::new(obj, ReferenceKind::Weak));
        }
        assert_eq!(string_pool.len(), 17);

        let gc = vm.garbage_collector();
        gc.collect_full_async().await?;
        gc.collect_full_async().await?;
        string_pool.prune_cleared();

        for (idx, weak) in weaks.iter().enumerate() {
            assert!(
                weak.is_cleared(),
                "ephemeral interned string {idx} should be reclaimed by GC"
            );
        }
        assert_eq!(string_pool.len(), 1);

        let kept_again = string_pool.intern(&thread, "kept-live-interned").await?;
        assert_same_string(&kept, &kept_again);

        let recreated = string_pool.intern(&thread, "ephemeral-intern-0").await?;
        assert_eq!(recreated.as_string()?, "ephemeral-intern-0");
        assert_eq!(string_pool.len(), 2);
        Ok(())
    }

    fn assert_same_string(left: &Value, right: &Value) {
        assert!(matches!(
            (left, right),
            (Value::Object(Some(left)), Value::Object(Some(right))) if left.ptr_eq(right)
        ));
    }

    #[tokio::test]
    async fn test_string_pool_default_and_duplicate_insert_race() -> Result<()> {
        let (_vm, thread) = thread().await?;
        let pool = StringPool::default();
        assert_eq!(
            pool.insert_or_get_live(JavaString::from("null"), Value::Object(None)),
            Value::Object(None)
        );
        let first = "race-key".to_object(&thread).await?;
        let second = "race-key".to_object(&thread).await?;
        let winner1 = pool.insert_or_get_live(JavaString::from("race-key"), first.clone());
        let winner2 = pool.insert_or_get_live(JavaString::from("race-key"), second);
        assert_same_string(&first, &winner1);
        assert_same_string(&first, &winner2);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_string_pool_prune_cleared_stays_lock_free_under_reference_lock() {
        use ristretto_classfile::BaseType;
        use ristretto_classloader::GcObject;
        use ristretto_gc::{ClassUnloadingHook, GarbageCollector, ObjectHeader};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        struct PoolPruneHook(Arc<StringPool>);

        impl ClassUnloadingHook for PoolPruneHook {
            fn trace_all_for_young(&self, _visit: &mut dyn FnMut(*mut ObjectHeader)) {}

            fn trace_marked_full(
                &self,
                _cycle_id: u64,
                _is_live: &dyn Fn(*mut ObjectHeader) -> bool,
                _visit: &mut dyn FnMut(*mut ObjectHeader),
            ) -> bool {
                // Exercises `prune_cleared()` while `acquire_ref_lock_with_drained_marks()`
                // holds `reference_lock` with `satb_active == 1`.
                self.0.prune_cleared();
                false
            }

            fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
        }

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let gc = GarbageCollector::new();
            let pool = Arc::new(StringPool::new());
            let kept =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4).expect("kept alloc");
            let ephemeral = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)
                .expect("ephemeral alloc");

            let _ = pool
                .insert_or_get_live(JavaString::from("kept"), Value::Object(Some(kept.clone())));
            let _ = pool.insert_or_get_live(
                JavaString::from("ephemeral"),
                Value::Object(Some(ephemeral)),
            );
            assert_eq!(pool.len(), 2);

            gc.register_class_unloading_hook(Arc::new(PoolPruneHook(Arc::clone(&pool))));
            gc.collect_full().expect("first full gc");
            gc.collect_full().expect("second full gc");
            assert_eq!(pool.len(), 1);

            drop(kept);
            gc.stop().expect("stop gc");
            let _ = tx.send(());
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(()) => handle.join().expect("worker join"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.join().expect("worker thread panicked");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!(
                    "deadlocked calling StringPool::prune_cleared() while reference_lock was held"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_string_pool_try_intern_java_str_sync() -> Result<()> {
        let (vm, thread) = thread().await?;
        let pool = StringPool::new();
        // Ensure `java.lang.String` is loaded and cached before testing the sync TLAB path.
        let _ = "init-string-class".to_object(&thread).await?;
        let gc = vm.garbage_collector();
        let ctx = gc.register_context();

        for input in [
            "",
            "sync-ldc-ascii",
            "caf\u{00e9}",
            "\u{2030}\u{221e}\u{2212}",
            "a\0b",
            "\u{1f600}",
        ] {
            let js = JavaString::from(input);
            let sync_val = ctx.with(|| -> Result<Value> {
                let _prime = ristretto_classloader::GcObject::try_from_primitive_slice(
                    gc,
                    ristretto_gc::TYPE_ID_BYTE_ARRAY,
                    &[0i8; 8],
                )?;
                Ok(pool
                    .try_intern_java_str_sync(&vm, &js)
                    .expect("sync TLAB interning should succeed once String is initialized"))
            })?;
            assert_eq!(sync_val.as_string()?, input);
            let async_val = pool.intern_java_str(&thread, &js).await?;
            assert_same_string(&sync_val, &async_val);
            let sync_hit = pool
                .try_intern_java_str_sync(&vm, &js)
                .expect("second sync interning should hit pool");
            assert_same_string(&sync_val, &sync_hit);
        }
        Ok(())
    }
}
