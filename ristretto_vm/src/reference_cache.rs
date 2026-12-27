//! VM-owned reference tables, indexed by constant pool index within each caller class/version.

use dashmap::DashMap;
use portable_atomic::{AtomicU64, Ordering as PortableOrdering};
use ristretto_classfile::ClassFile;
use ristretto_classloader::Class;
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

/// The map is consulted once per frame; hits use the frame's indexed table directly.
#[derive(Debug)]
pub(crate) struct ReferenceCache<T> {
    classes: DashMap<(usize, usize), Arc<ClassReferences<T>>, ahash::RandomState>,
    /// Secondary index mapping `class_ptr -> tables` so Full GC remark (`trace_caches_for_class`)
    /// runs in O(1) per marked class instead of scanning every cached class table (`O(N^2)`).
    by_class: DashMap<usize, Vec<Arc<ClassReferences<T>>>, ahash::RandomState>,
    /// Secondary index containing only tables whose declaring class is unloadable so Young GC root
    /// tracing runs in O(unloadable) instead of scanning all boot/app class tables.
    unloadable: DashMap<(usize, usize), Arc<ClassReferences<T>>, ahash::RandomState>,
    epoch: AtomicU64,
}

impl<T: Default> ReferenceCache<T> {
    pub(crate) fn new() -> Self {
        Self {
            classes: DashMap::with_hasher(ahash::RandomState::new()),
            by_class: DashMap::with_hasher(ahash::RandomState::new()),
            unloadable: DashMap::with_hasher(ahash::RandomState::new()),
            epoch: AtomicU64::new(0),
        }
    }

    #[inline]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(PortableOrdering::Acquire)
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
        if let Some(entries) = self.classes.get(&identity) {
            return entries.clone();
        }
        let mut inserted = false;
        let table = self
            .classes
            .entry(identity)
            .or_insert_with(|| {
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
            })
            .clone();
        if inserted {
            self.by_class
                .entry(class_ptr)
                .or_default()
                .push(table.clone());
            if class.is_unloadable() {
                self.unloadable
                    .entry(identity)
                    .or_insert_with(|| table.clone());
            }
        }
        table
    }

    /// Invalidate all existing tables and remove them so subsequent lookups re-resolve cleanly.
    pub(crate) fn clear(&self) {
        self.epoch.fetch_add(1, PortableOrdering::AcqRel);
        for entry in &self.classes {
            entry.value().invalidate();
        }
        self.classes.clear();
        self.by_class.clear();
        self.unloadable.clear();
    }

    /// Visits cached tables owned by `class_ptr` in O(1) time (used by Full GC Remark).
    #[inline]
    pub(crate) fn for_class_tables(
        &self,
        class_ptr: usize,
        mut f: impl FnMut(&ClassReferences<T>),
    ) {
        if let Some(tables) = self.by_class.get(&class_ptr) {
            for table in tables.value() {
                f(table);
            }
        }
    }

    /// Visits only cached tables owned by unloadable classes (O(unloadable) Young GC fast path).
    pub(crate) fn for_each_unloadable_table(&self, mut f: impl FnMut(usize, &ClassReferences<T>)) {
        if self.unloadable.is_empty() {
            return;
        }
        for entry in &self.unloadable {
            f(entry.key().0, entry.value());
        }
    }

    /// Retains tables for which `keep(class_ptr, table)` returns `true`, invalidating and
    /// removing all others (used during post-sweep class unloading).
    pub(crate) fn retain_with_invalidation(
        &self,
        mut keep: impl FnMut(usize, &ClassReferences<T>) -> bool,
    ) {
        let mut invalidated_classes: Vec<usize> = Vec::new();
        self.classes.retain(|&identity @ (class_ptr, _), table| {
            if keep(class_ptr, table) {
                true
            } else {
                table.invalidate();
                self.unloadable.remove(&identity);
                invalidated_classes.push(class_ptr);
                false
            }
        });
        for class_ptr in invalidated_classes {
            self.by_class.remove_if_mut(&class_ptr, |_, tables| {
                tables.retain(|t| !t.is_invalidated());
                tables.is_empty()
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.classes.len()
    }
}
