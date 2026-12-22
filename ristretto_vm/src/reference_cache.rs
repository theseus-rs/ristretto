//! VM-owned reference tables, indexed by constant pool index within each caller class/version.

use ahash::AHashMap;
use portable_atomic::{AtomicU64, Ordering as PortableOrdering};
use ristretto_classfile::ClassFile;
use ristretto_classloader::Class;
use ristretto_gc::sync::RwLock;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A table retains its class (and optional redefined class file), preventing pointer reuse and
/// distinguishing defining loaders as well as redefined constant-pool versions.
#[derive(Debug)]
pub(crate) struct ClassReferences<T> {
    class: Arc<Class>,
    _class_file: Option<Arc<ClassFile<'static>>>,
    invalidated: AtomicBool,
    entries: Box<[T]>,
}

impl<T> ClassReferences<T> {
    pub(crate) fn class(&self) -> &Arc<Class> {
        &self.class
    }

    pub(crate) fn entries(&self) -> &[T] {
        &self.entries
    }

    pub(crate) fn get(&self, index: u16) -> Option<&T> {
        self.entries.get(usize::from(index))
    }

    #[inline]
    pub(crate) fn is_invalidated(&self) -> bool {
        self.invalidated.load(Ordering::Acquire)
    }

    pub(crate) fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
    }
}

type ReferenceMap<T> = AHashMap<(usize, usize), Arc<ClassReferences<T>>>;

#[derive(Debug)]
struct ReferenceCacheInner<T> {
    classes: ReferenceMap<T>,
    /// Secondary index mapping `class_ptr -> tables` so Full GC remark (`trace_caches_for_class`)
    /// runs in O(1) per marked class instead of scanning every cached class table (`O(N^2)`).
    by_class: AHashMap<usize, Vec<Arc<ClassReferences<T>>>>,
    /// Secondary index containing only tables whose declaring class is unloadable so Young GC root
    /// tracing runs in O(unloadable) instead of scanning all boot/app class tables.
    unloadable: ReferenceMap<T>,
}

/// The map is consulted once per frame; hits use the frame's indexed table directly.
#[derive(Debug)]
pub(crate) struct ReferenceCache<T> {
    inner: RwLock<ReferenceCacheInner<T>>,
    has_unloadable: AtomicBool,
    epoch: AtomicU64,
}

impl<T: Default> ReferenceCache<T> {
    pub(crate) fn new() -> Self {
        Self {
            inner: RwLock::new(ReferenceCacheInner {
                classes: AHashMap::default(),
                by_class: AHashMap::default(),
                unloadable: AHashMap::default(),
            }),
            has_unloadable: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
        }
    }

    #[inline]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(PortableOrdering::Acquire)
    }

    #[inline]
    pub(crate) fn epoch_relaxed(&self) -> u64 {
        self.epoch.load(PortableOrdering::Relaxed)
    }

    /// Returns an existing reference table for `(class, class_file)` without allocating one.
    #[inline]
    pub(crate) fn try_for_class_file(
        &self,
        class: &Arc<Class>,
        class_file: Option<&Arc<ClassFile<'static>>>,
    ) -> Option<Arc<ClassReferences<T>>> {
        let class_ptr = Arc::as_ptr(class) as usize;
        let cf_ptr = match class_file {
            Some(cf) => Arc::as_ptr(cf) as usize,
            None => std::ptr::from_ref(class.class_file()) as usize,
        };
        self.inner.read().classes.get(&(class_ptr, cf_ptr)).cloned()
    }

    pub(crate) fn for_class(&self, class: &Arc<Class>) -> Arc<ClassReferences<T>> {
        if class.redefinition_version() == 0 {
            self.for_class_file(class, None)
        } else {
            let class_file = class.current_class_file();
            self.for_class_file(class, Some(&class_file))
        }
    }

    pub(crate) fn for_class_file(
        &self,
        class: &Arc<Class>,
        class_file: Option<&Arc<ClassFile<'static>>>,
    ) -> Arc<ClassReferences<T>> {
        let class_ptr = Arc::as_ptr(class) as usize;
        let (cf_ptr, cp_len) = match class_file {
            Some(cf) => (Arc::as_ptr(cf) as usize, cf.constant_pool.len()),
            None => (
                std::ptr::from_ref(class.class_file()) as usize,
                class.constant_pool().len(),
            ),
        };
        let identity = (class_ptr, cf_ptr);
        if let Some(entries) = self.inner.read().classes.get(&identity) {
            return Arc::clone(entries);
        }
        let mut inner = self.inner.write();
        let mut inserted = false;
        let table = Arc::clone(inner.classes.entry(identity).or_insert_with(|| {
            inserted = true;
            Arc::new(ClassReferences {
                class: class.clone(),
                _class_file: class_file.cloned(),
                invalidated: AtomicBool::new(false),
                // CP indices start at one; the length includes wide constant placeholders.
                entries: std::iter::repeat_with(|| T::default())
                    .take(cp_len + 1)
                    .collect(),
            })
        }));
        if inserted {
            inner
                .by_class
                .entry(class_ptr)
                .or_default()
                .push(Arc::clone(&table));
            if class.is_unloadable() {
                inner
                    .unloadable
                    .entry(identity)
                    .or_insert_with(|| Arc::clone(&table));
                self.has_unloadable.store(true, Ordering::Release);
            }
        }
        table
    }

    /// Invalidate all existing tables and remove them so subsequent lookups re-resolve cleanly.
    pub(crate) fn clear(&self) {
        let mut inner = self.inner.write();
        for table in inner.classes.values() {
            table.invalidate();
        }
        inner.classes.clear();
        inner.by_class.clear();
        inner.unloadable.clear();
        self.has_unloadable.store(false, Ordering::Release);
        self.epoch.fetch_add(1, PortableOrdering::AcqRel);
    }

    /// Visits cached tables owned by `class_ptr` in O(1) time (used by Full GC Remark).
    #[inline]
    pub(crate) fn for_class_tables(
        &self,
        class_ptr: usize,
        mut f: impl FnMut(&ClassReferences<T>),
    ) {
        let inner = self.inner.read();
        if let Some(tables) = inner.by_class.get(&class_ptr) {
            for table in tables {
                f(table);
            }
        }
    }

    /// Visits only cached tables owned by unloadable classes (O(unloadable) Young GC fast path).
    pub(crate) fn for_each_unloadable_table(&self, mut f: impl FnMut(usize, &ClassReferences<T>)) {
        if !self.has_unloadable.load(Ordering::Acquire) {
            return;
        }
        let inner = self.inner.read();
        for (&(class_ptr, _), table) in &inner.unloadable {
            f(class_ptr, table);
        }
    }

    /// Retains tables for which `keep(class_ptr, table)` returns `true`, invalidating and
    /// removing all others (used during post-sweep class unloading).
    pub(crate) fn retain_with_invalidation(
        &self,
        mut keep: impl FnMut(usize, &ClassReferences<T>) -> bool,
    ) {
        let mut inner = self.inner.write();
        let mut removed = Vec::new();
        inner.classes.retain(|&identity @ (class_ptr, _), table| {
            if keep(class_ptr, table) {
                true
            } else {
                table.invalidate();
                removed.push(identity);
                false
            }
        });
        if !removed.is_empty() {
            for &identity @ (class_ptr, _) in &removed {
                inner.unloadable.remove(&identity);
                if let Some(tables) = inner.by_class.get_mut(&class_ptr) {
                    tables.retain(|t| !t.is_invalidated());
                    if tables.is_empty() {
                        inner.by_class.remove(&class_ptr);
                    }
                }
            }
            if inner.unloadable.is_empty() {
                self.has_unloadable.store(false, Ordering::Release);
            }
            self.epoch.fetch_add(1, PortableOrdering::AcqRel);
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.read().classes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_21};

    fn make_class(name: &str, unloadable: bool) -> crate::Result<Arc<Class>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class(name)?;
        let super_class = cp.add_class("java/lang/Object")?;
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class,
            super_class,
            ..Default::default()
        };
        if unloadable {
            Ok(Class::from_hidden_with_options(None, cf, 1, false)?)
        } else {
            Ok(Class::from(None, cf)?)
        }
    }

    #[test]
    fn retain_with_invalidation_bumps_epoch_and_clears_unloadable() -> crate::Result<()> {
        let cache: ReferenceCache<u32> = ReferenceCache::new();
        let perm = make_class("PermCacheClass", false)?;
        let unload = make_class("UnloadCacheClass", true)?;
        assert!(!perm.is_unloadable());
        assert!(unload.is_unloadable());

        let perm_table = cache.for_class(&perm);
        let unload_table = cache.for_class(&unload);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.epoch(), 0);

        let mut unload_count = 0usize;
        cache.for_each_unloadable_table(|_, _| unload_count += 1);
        assert_eq!(unload_count, 1);

        // Retaining everything must NOT bump epoch.
        cache.retain_with_invalidation(|_, _| true);
        assert_eq!(cache.epoch(), 0);
        assert!(!perm_table.is_invalidated());
        assert!(!unload_table.is_invalidated());

        // Evicting only `unload` must invalidate it, bump epoch, and empty the unloadable index.
        let unload_ptr = Arc::as_ptr(&unload) as usize;
        cache.retain_with_invalidation(|ptr, _| ptr != unload_ptr);
        assert_eq!(cache.epoch(), 1);
        assert!(!perm_table.is_invalidated());
        assert!(unload_table.is_invalidated());
        assert_eq!(cache.len(), 1);
        let mut remaining_unloadable = 0usize;
        cache.for_each_unloadable_table(|_, _| remaining_unloadable += 1);
        assert_eq!(remaining_unloadable, 0);

        // `clear()` must invalidate remaining tables, bump epoch, and empty both indices.
        cache.clear();
        assert_eq!(cache.epoch(), 2);
        assert!(perm_table.is_invalidated());
        assert_eq!(cache.len(), 0);
        Ok(())
    }
}
