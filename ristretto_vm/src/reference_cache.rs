//! VM-owned reference tables, indexed by constant pool index within each caller class/version.

use dashmap::DashMap;
use ristretto_classfile::ClassFile;
use ristretto_classloader::Class;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A table retains its class (and optional redefined class file), preventing pointer reuse and
/// distinguishing defining loaders as well as redefined constant-pool versions.
#[derive(Debug)]
pub(crate) struct ClassReferences<T> {
    _class: Arc<Class>,
    _class_file: Option<Arc<ClassFile<'static>>>,
    invalidated: AtomicBool,
    entries: Box<[T]>,
}

impl<T> ClassReferences<T> {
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
    classes: DashMap<(usize, usize), Arc<ClassReferences<T>>>,
}

impl<T: Default> ReferenceCache<T> {
    pub(crate) fn new() -> Self {
        Self {
            classes: DashMap::new(),
        }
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
        self.classes
            .entry(identity)
            .or_insert_with(|| {
                Arc::new(ClassReferences {
                    _class: class.clone(),
                    _class_file: class_file.cloned(),
                    invalidated: AtomicBool::new(false),
                    // CP indices start at one; the length includes wide constant placeholders.
                    entries: std::iter::repeat_with(|| T::default())
                        .take(cp_len + 1)
                        .collect(),
                })
            })
            .clone()
    }

    /// Invalidate all existing tables and remove them so subsequent lookups re-resolve cleanly.
    pub(crate) fn clear(&self) {
        for entry in &self.classes {
            entry.value().invalidate();
        }
        self.classes.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.classes.len()
    }
}
