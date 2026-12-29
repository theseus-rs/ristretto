//! RAII root guard [`GcRootGuard`] for Rust `Gc<T>` handles.

use crate::collector::{GarbageCollector, Trace};
use crate::gc::{Gc, OwnedRoot};
use std::hash::{Hash, Hasher};
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use triomphe::Arc as RootArc;

/// RAII guard holding a strong global root for a managed `Gc<T>` object.
///
/// Cloning shares the underlying root registration; dropping the last guard (and any
/// rooted `Gc<T>` derived from it) releases the global root.
pub struct GcRootGuard<T: Trace> {
    root: Gc<T>,
    registration: RootArc<OwnedRoot>,
}

impl<T: Trace> GcRootGuard<T> {
    pub(crate) fn new(
        collector: Arc<GarbageCollector>,
        slot: crate::handles::GlobalRootSlot,
        root: Gc<T>,
    ) -> Self {
        let registration = RootArc::new(OwnedRoot {
            collector,
            slot,
            header: root.header_ptr(),
        });
        Self { root, registration }
    }

    /// Transfers root ownership into a standalone owning [`Gc<T>`].
    #[must_use]
    pub fn into_rooted(self) -> Gc<T> {
        let guard = ManuallyDrop::new(self);
        // SAFETY: consume both fields once without running custom Drop.
        let (root, registration) = unsafe {
            (
                std::ptr::read(&raw const guard.root),
                std::ptr::read(&raw const guard.registration),
            )
        };
        root.with_registration(registration)
    }

    /// Compatibility alias for [`Self::into_rooted`].
    #[must_use]
    pub fn into_retained(self) -> Gc<T> {
        self.into_rooted()
    }

    /// Returns an owning clone of the underlying `Gc<T>` sharing this guard's root.
    #[must_use]
    pub fn clone_gc(&self) -> Gc<T> {
        self.root.clone_with_registration(self.registration.clone())
    }
}

impl<T: Trace> Drop for GcRootGuard<T> {
    fn drop(&mut self) {
        self.root.suppress_guard_edge_barrier(&self.registration);
    }
}

impl<T: Trace> Clone for GcRootGuard<T> {
    fn clone(&self) -> Self {
        let registration = self.registration.clone();
        Self {
            // SAFETY: this guard retains `registration` alongside `root`.
            root: unsafe { self.root.clone_for_guard(&registration) },
            registration,
        }
    }
}

impl<T: Trace> Deref for GcRootGuard<T> {
    type Target = Gc<T>;

    fn deref(&self) -> &Self::Target {
        &self.root
    }
}

impl<T: Trace> DerefMut for GcRootGuard<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.root = self.root.clone_with_registration(self.registration.clone());
        &mut self.root
    }
}

// SAFETY: `GcRootGuard` always retains an independent strong root.
unsafe impl<T: Trace> Trace for GcRootGuard<T> {
    fn trace(&self, collector: &GarbageCollector) {
        self.root.trace(collector);
    }
}

impl<T: Trace + PartialEq> PartialEq for GcRootGuard<T> {
    fn eq(&self, other: &Self) -> bool {
        *self.root == *other.root
    }
}

impl<T: Trace + Eq> Eq for GcRootGuard<T> {}

impl<T: Trace + Hash> Hash for GcRootGuard<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.root.hash(state);
    }
}

impl<T: Trace + PartialOrd> PartialOrd for GcRootGuard<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        self.root.partial_cmp(&other.root)
    }
}

impl<T: Trace + Ord> Ord for GcRootGuard<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.root.cmp(&other.root)
    }
}

impl<T: Trace + std::fmt::Debug> std::fmt::Debug for GcRootGuard<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.root.fmt(f)
    }
}

impl<T: Trace + std::fmt::Display> std::fmt::Display for GcRootGuard<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.root.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;

    #[test]
    fn root_guard_ordering_hashing_and_formatting_delegate_to_value() {
        let gc = GarbageCollector::new();
        let a = Gc::new(&gc, 10u32);
        let b = Gc::new(&gc, 20u32);
        let a2 = Gc::new(&gc, 10u32);

        assert_eq!(a, a2);
        assert_ne!(a, b);
        assert_eq!(a.partial_cmp(&b), Some(std::cmp::Ordering::Less));
        assert_eq!(b.cmp(&a), std::cmp::Ordering::Greater);
        assert_eq!(format!("{a:?}"), "10");
        assert_eq!(format!("{b}"), "20");

        let mut h1 = DefaultHasher::new();
        let mut h2 = DefaultHasher::new();
        a.hash(&mut h1);
        a2.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
    }
}
