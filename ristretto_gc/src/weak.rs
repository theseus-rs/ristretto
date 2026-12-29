//! Conditional heap references (`Soft`, `Weak`, `Final`, `Phantom`, `PhantomRetained`)
//! integrated with the Generational Immix collector's 5-step Java reference processor.

use crate::collector::{GarbageCollector, Trace};
use crate::gc::Gc;
use crate::handles::GlobalRootSlot;
use crate::header::{ObjectHeader, rust_type_matches};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Weak};

/// Reachability strength of a Java reference's referent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReferenceKind {
    /// Soft references use an eager clearing policy.
    Soft,
    /// A weak edge does not keep the referent alive.
    Weak,
    /// A final reference retains its referent until the finalizer clears it.
    Final,
    /// Phantom processing follows final-reference tracing.
    Phantom,
    /// Java 8 phantom references retain the referent until explicitly cleared.
    PhantomRetained,
}

/// Internal tracking slot for one conditional edge registered on a collector.
pub(crate) struct WeakSlot {
    pub target: AtomicPtr<ObjectHeader>,
    pub owner: AtomicPtr<ObjectHeader>,
    pub kind: ReferenceKind,
    pub cleared: AtomicBool,
    pub enqueued: AtomicBool,
    /// True once `target` has been promoted to the old generation; minor collections skip it.
    pub target_old: AtomicBool,
}

// SAFETY: pointers in `WeakSlot` belong to the collector's heap and are synchronized under
// the collector's reference-processing lock during clear/upgrade transitions.
unsafe impl Send for WeakSlot {}
// SAFETY: all fields are atomic and synchronized with the collector.
unsafe impl Sync for WeakSlot {}

impl std::fmt::Debug for WeakSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakSlot")
            .field("kind", &self.kind)
            .field("cleared", &self.cleared.load(Ordering::Relaxed))
            .field("enqueued", &self.enqueued.load(Ordering::Relaxed))
            .field("target_old", &self.target_old.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// A conditional edge that can be upgraded to a separately rooted handle while its referent lives.
#[derive(Debug)]
pub struct GcWeak<T> {
    collector: Weak<GarbageCollector>,
    slot: Arc<WeakSlot>,
    marker: PhantomData<T>,
}

// SAFETY: `WeakSlot` synchronization ensures safe cross-thread reference inspection/upgrade.
unsafe impl<T: Send + Sync> Send for GcWeak<T> {}
// SAFETY: shared `GcWeak` only performs atomic/synchronized slot operations.
unsafe impl<T: Send + Sync> Sync for GcWeak<T> {}

impl<T> Clone for GcWeak<T> {
    fn clone(&self) -> Self {
        Self {
            collector: self.collector.clone(),
            slot: self.slot.clone(),
            marker: PhantomData,
        }
    }
}

impl<T: Trace + 'static> GcWeak<T> {
    /// Makes a weak edge. `owner` is the managed Reference payload address, or `0` for a host weak handle.
    #[must_use]
    pub fn new(target: &Gc<T>, kind: ReferenceKind, owner: usize) -> Self {
        let collector = target.collector();
        let target_header = target.header_ptr();
        let gc = collector.upgrade();
        let owner_header = if owner == 0 {
            std::ptr::null_mut()
        } else {
            gc.as_ref()
                .and_then(|gc| gc.arena().header_from_payload_addr(owner))
                .unwrap_or_else(|| {
                    // Fallback if caller passed an address outside current lookup.
                    // SAFETY: best-effort header recovery from payload address.
                    unsafe {
                        ObjectHeader::from_payload_ptr(std::ptr::with_exposed_provenance(owner))
                    }
                })
        };
        // SAFETY: `target` is a live `Gc<T>`, so `target_header` is initialized.
        let target_old = !target_header.is_null() && unsafe { (&*target_header).is_old() };
        let slot = Arc::new(WeakSlot {
            target: AtomicPtr::new(target_header),
            owner: AtomicPtr::new(owner_header),
            kind,
            cleared: AtomicBool::new(target_header.is_null()),
            enqueued: AtomicBool::new(false),
            target_old: AtomicBool::new(target_old),
        });
        if let Some(gc) = &gc {
            gc.register_weak_slot(&slot);
        }
        Self {
            collector,
            slot,
            marker: PhantomData,
        }
    }

    /// Returns true if this weak edge still refers to `target`.
    #[must_use]
    pub fn refers_to(&self, target: &Gc<T>) -> bool {
        if self.slot.cleared.load(Ordering::Acquire) {
            return false;
        }
        let current = self.slot.target.load(Ordering::Acquire);
        !current.is_null() && current == target.header_ptr()
    }

    /// Returns true if this reference has been cleared (explicitly or by GC).
    #[must_use]
    pub fn is_cleared(&self) -> bool {
        self.slot.cleared.load(Ordering::Acquire)
            || self.slot.target.load(Ordering::Acquire).is_null()
    }

    /// Attempts to upgrade this conditional reference into an owning rooted [`Gc<T>`].
    ///
    /// Synchronizes with reference clearing and executes a SATB resurrection barrier so
    /// an upgraded referent is guaranteed to survive any concurrent marking cycle.
    #[must_use]
    pub fn upgrade(&self) -> Option<Gc<T>> {
        let gc = self.collector.upgrade()?;
        let _guard = gc.reference_processing_lock();
        if self.slot.cleared.load(Ordering::Acquire) {
            return None;
        }
        let header = self.slot.target.load(Ordering::Acquire);
        if header.is_null() {
            return None;
        }
        // SAFETY: while holding `reference_processing_lock` with `!cleared`, `header` is live.
        let type_id = unsafe { (&*header).type_id };
        if !rust_type_matches::<T>(type_id) {
            return None;
        }
        // Publish the root before checking for marking. A cycle starting during the
        // upgrade must either scan the new root or see its resurrection barrier.
        let rooted = Gc::from_live_header_rooted(&gc, header);
        gc.shade_for_resurrection(header);
        Some(rooted)
    }

    /// Permanently clears this reference.
    pub fn clear(&self) {
        if let Some(gc) = self.collector.upgrade() {
            let _guard = gc.reference_processing_lock();
            self.slot.cleared.store(true, Ordering::Release);
            self.slot
                .target
                .store(std::ptr::null_mut(), Ordering::Release);
        } else {
            self.slot.cleared.store(true, Ordering::Release);
            self.slot
                .target
                .store(std::ptr::null_mut(), Ordering::Release);
        }
    }

    /// Updates the managed `Reference` owner object address associated with this slot.
    pub fn set_owner(&self, owner: usize) {
        let owner_header = if owner == 0 {
            std::ptr::null_mut()
        } else {
            self.collector
                .upgrade()
                .and_then(|gc| gc.arena().header_from_payload_addr(owner))
                .unwrap_or_else(|| {
                    // SAFETY: fallback payload-to-header offset.
                    unsafe {
                        ObjectHeader::from_payload_ptr(std::ptr::with_exposed_provenance(owner))
                    }
                })
        };
        self.slot.owner.store(owner_header, Ordering::Release);
    }
}

// SAFETY: `GcWeak` is a conditional edge; strong tracing does not keep its referent alive.
unsafe impl<T: Trace> Trace for GcWeak<T> {
    fn may_contain_gc_references() -> bool {
        false
    }

    fn needs_write_barrier(&self) -> bool {
        false
    }

    fn trace(&self, _collector: &GarbageCollector) {}
}

/// Host-side conditional weak edge pointing directly to a flat Immix [`ObjectHeader`].
///
/// Cleared automatically during GC reference processing when the target becomes unreachable.
#[derive(Clone, Debug)]
pub struct FlatWeak {
    collector: Weak<GarbageCollector>,
    slot: Arc<WeakSlot>,
}

// SAFETY: `WeakSlot` synchronization ensures safe cross-thread reference inspection/upgrade.
unsafe impl Send for FlatWeak {}
// SAFETY: shared `FlatWeak` only performs atomic/synchronized slot operations.
unsafe impl Sync for FlatWeak {}

impl FlatWeak {
    /// Creates a new weak edge targeting `target_header` in `collector`.
    ///
    /// # Safety
    /// `target_header` must be null or point to a currently live flat Immix object belonging to `collector`.
    #[must_use]
    pub unsafe fn new(
        collector: Weak<GarbageCollector>,
        target_header: *mut ObjectHeader,
        kind: ReferenceKind,
    ) -> Self {
        let gc = collector.upgrade();
        // SAFETY: caller guarantees `target_header` is null or live.
        let target_old = !target_header.is_null() && unsafe { (&*target_header).is_old() };
        let slot = Arc::new(WeakSlot {
            target: AtomicPtr::new(target_header),
            owner: AtomicPtr::new(std::ptr::null_mut()),
            kind,
            cleared: AtomicBool::new(target_header.is_null()),
            enqueued: AtomicBool::new(false),
            target_old: AtomicBool::new(target_old),
        });
        if let Some(gc) = &gc {
            gc.register_weak_slot(&slot);
        }
        Self { collector, slot }
    }

    /// Returns true if this weak reference still points to `target_header`, without resurrecting
    /// the referent during concurrent marking.
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC callbacks such as
    /// [`ClassUnloadingHook`](crate::ClassUnloadingHook) (and mutators holding locks acquired by
    /// those callbacks) must not call this method.
    #[must_use]
    pub fn refers_to(&self, target_header: *mut ObjectHeader) -> bool {
        if target_header.is_null() {
            return self.is_cleared();
        }
        let gc = self.collector.upgrade();
        let _guard = gc
            .as_ref()
            .and_then(|gc| gc.satb_is_active().then(|| gc.reference_processing_lock()));
        if self.slot.cleared.load(Ordering::Acquire) {
            return false;
        }
        let current = self.slot.target.load(Ordering::Acquire);
        !current.is_null() && current == target_header
    }

    /// Returns true if this weak reference has been cleared, without resurrecting the referent
    /// during concurrent marking.
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC callbacks such as
    /// [`ClassUnloadingHook`](crate::ClassUnloadingHook) must read [`Self::target_header_raw`]
    /// instead, and mutators must not call this while holding any lock acquired by those callbacks.
    #[must_use]
    pub fn is_cleared(&self) -> bool {
        let gc = self.collector.upgrade();
        let _guard = gc
            .as_ref()
            .and_then(|gc| gc.satb_is_active().then(|| gc.reference_processing_lock()));
        self.slot.cleared.load(Ordering::Acquire)
            || self.slot.target.load(Ordering::Acquire).is_null()
    }

    /// Returns the raw target `ObjectHeader` pointer if this weak reference has not been cleared.
    ///
    /// Intended for GC reachability/unloading callbacks executing within a collection cycle.
    #[must_use]
    pub fn target_header_raw(&self) -> *mut ObjectHeader {
        if self.slot.cleared.load(Ordering::Acquire) {
            return std::ptr::null_mut();
        }
        self.slot.target.load(Ordering::Acquire)
    }

    /// Emits a SATB pre-write shade for the target if concurrent marking is currently active.
    pub fn shade_for_satb(&self) {
        if self.slot.cleared.load(Ordering::Acquire) {
            return;
        }
        if let Some(gc) = self.collector.upgrade()
            && gc.satb_is_active()
        {
            let _guard = gc.reference_processing_lock();
            if self.slot.cleared.load(Ordering::Acquire) {
                return;
            }
            let header = self.slot.target.load(Ordering::Acquire);
            if !header.is_null() {
                gc.shade_for_resurrection(header);
            }
        }
    }

    /// Returns true if `self` and `other` refer to the same heap object (or both have been
    /// cleared), without resurrecting either referent during concurrent marking.
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC callbacks such as
    /// [`ClassUnloadingHook`](crate::ClassUnloadingHook) (and mutators holding locks acquired by
    /// those callbacks) must not call this method.
    #[must_use]
    pub fn same_target(&self, other: &Self) -> bool {
        let load_raw = |slot: &WeakSlot| -> *mut ObjectHeader {
            if slot.cleared.load(Ordering::Acquire) {
                std::ptr::null_mut()
            } else {
                slot.target.load(Ordering::Acquire)
            }
        };
        let gc_a = self.collector.upgrade();
        let gc_b = other.collector.upgrade();
        match (gc_a, gc_b) {
            (Some(a), Some(b)) if Arc::ptr_eq(&a, &b) => {
                let _guard = a.satb_is_active().then(|| a.reference_processing_lock());
                load_raw(&self.slot) == load_raw(&other.slot)
            }
            (Some(a), Some(b)) => {
                // Distinct collectors can only compare equal if both weak handles are cleared.
                let a_cleared = {
                    let _guard = a.satb_is_active().then(|| a.reference_processing_lock());
                    load_raw(&self.slot).is_null()
                };
                let b_cleared = {
                    let _guard = b.satb_is_active().then(|| b.reference_processing_lock());
                    load_raw(&other.slot).is_null()
                };
                a_cleared && b_cleared
            }
            (Some(a), None) => {
                let _guard = a.satb_is_active().then(|| a.reference_processing_lock());
                load_raw(&self.slot).is_null() && load_raw(&other.slot).is_null()
            }
            (None, Some(b)) => {
                let _guard = b.satb_is_active().then(|| b.reference_processing_lock());
                load_raw(&self.slot).is_null() && load_raw(&other.slot).is_null()
            }
            (None, None) => load_raw(&self.slot) == load_raw(&other.slot),
        }
    }

    /// Upgrades to a rooted `(Arc<GarbageCollector>, *mut ObjectHeader, GlobalRootSlot)` if live,
    /// firing the SATB resurrection barrier under `reference_lock`.
    #[must_use]
    pub fn upgrade_rooted(
        &self,
    ) -> Option<(Arc<GarbageCollector>, *mut ObjectHeader, GlobalRootSlot)> {
        let gc = self.collector.upgrade()?;
        let guard = gc.reference_processing_lock();
        if self.slot.cleared.load(Ordering::Acquire) {
            return None;
        }
        let header = self.slot.target.load(Ordering::Acquire);
        if header.is_null() {
            return None;
        }
        let root_slot = gc.root_flat_header(header);
        gc.shade_for_resurrection(header);
        drop(guard);
        Some((gc, header, root_slot))
    }

    /// Permanently clears this weak reference.
    pub fn clear(&self) {
        if let Some(gc) = self.collector.upgrade() {
            let _guard = gc.reference_processing_lock();
            self.slot.cleared.store(true, Ordering::Release);
            self.slot
                .target
                .store(std::ptr::null_mut(), Ordering::Release);
        } else {
            self.slot.cleared.store(true, Ordering::Release);
            self.slot
                .target
                .store(std::ptr::null_mut(), Ordering::Release);
        }
    }

    /// Executes an off-heap SATB write barrier before overwriting a slot that held this weak edge.
    ///
    /// Must not be called while holding any lock acquired by a
    /// [`ClassUnloadingHook`](crate::ClassUnloadingHook).
    pub fn write_barrier_overwrite(&self) {
        let Some(gc) = self.collector.upgrade() else {
            return;
        };
        if !gc.satb_is_active() {
            return;
        }
        let _guard = gc.reference_processing_lock();
        if self.slot.cleared.load(Ordering::Acquire) {
            return;
        }
        let target = self.slot.target.load(Ordering::Acquire);
        if !target.is_null() {
            gc.write_barrier_off_heap(target, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TYPE_ID_BYTE_ARRAY;
    use crate::collector::GarbageCollector;

    #[test]
    fn test_flat_weak_write_barrier_overwrite() {
        let gc = GarbageCollector::new();
        let tid = gc.register_type(crate::TypeDescriptor {
            kind: crate::FlatObjectKind::Instance,
            instance_size: 32,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 0,
            klass_owner: None,
        });
        let (header, root) = gc.alloc_flat_zeroed_rooted(32, tid, 0, 0).expect("alloc");
        // SAFETY: `header` is live and rooted in `gc`.
        let weak = unsafe { FlatWeak::new(Arc::downgrade(&gc), header, ReferenceKind::Weak) };

        // SATB inactive path.
        weak.write_barrier_overwrite();

        // SATB active path.
        // SAFETY: `satb_active_flag_ptr` points to the live collector's `AtomicU8`.
        unsafe {
            (&*gc.satb_active_flag_ptr()).store(1, Ordering::Release);
        }
        weak.write_barrier_overwrite();

        // Cleared path under active SATB.
        weak.clear();
        weak.write_barrier_overwrite();
        // SAFETY: `satb_active_flag_ptr` points to the live collector's `AtomicU8`.
        unsafe {
            (&*gc.satb_active_flag_ptr()).store(0, Ordering::Release);
        }

        gc.unroot_flat_header(root, header);
        gc.stop().expect("stop");
        drop(gc);

        // Dropped collector path.
        weak.write_barrier_overwrite();
    }

    #[test]
    fn test_flat_weak_target_header_raw_and_shade_for_satb() {
        let gc = GarbageCollector::new();
        let tid = gc.register_type(crate::TypeDescriptor {
            kind: crate::FlatObjectKind::Instance,
            instance_size: 32,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 0,
            klass_owner: None,
        });
        let (header, root) = gc.alloc_flat_zeroed_rooted(32, tid, 0, 0).expect("alloc");
        // SAFETY: `header` is live and rooted in `gc`.
        let weak = unsafe { FlatWeak::new(Arc::downgrade(&gc), header, ReferenceKind::Weak) };
        assert_eq!(weak.target_header_raw(), header);

        // SATB inactive path.
        weak.shade_for_satb();

        // SATB active path.
        // SAFETY: `satb_active_flag_ptr` points to the live collector's `AtomicU8`.
        unsafe {
            (&*gc.satb_active_flag_ptr()).store(1, Ordering::Release);
        }
        weak.shade_for_satb();
        // SAFETY: `satb_active_flag_ptr` points to the live collector's `AtomicU8`.
        unsafe {
            (&*gc.satb_active_flag_ptr()).store(0, Ordering::Release);
        }

        // Cleared paths for both `target_header_raw` and `shade_for_satb`.
        weak.clear();
        assert!(weak.target_header_raw().is_null());
        weak.shade_for_satb();

        gc.unroot_flat_header(root, header);
        gc.stop().expect("stop");
    }

    #[test]
    fn test_flat_weak_refers_to_is_cleared_and_same_target() {
        let gc1 = GarbageCollector::new();
        let gc2 = GarbageCollector::new();
        let (h1, r1) = gc1
            .alloc_flat_zeroed_rooted(32, TYPE_ID_BYTE_ARRAY, 16, 0)
            .expect("alloc h1");
        let (h2, r2) = gc1
            .alloc_flat_zeroed_rooted(32, TYPE_ID_BYTE_ARRAY, 16, 0)
            .expect("alloc h2");
        let (h3, r3) = gc2
            .alloc_flat_zeroed_rooted(32, TYPE_ID_BYTE_ARRAY, 16, 0)
            .expect("alloc h3");

        // SAFETY: `h1` is a live rooted flat header in `gc1`.
        let w1a = unsafe { FlatWeak::new(Arc::downgrade(&gc1), h1, ReferenceKind::Weak) };
        // SAFETY: `h1` is a live rooted flat header in `gc1`.
        let w1b = unsafe { FlatWeak::new(Arc::downgrade(&gc1), h1, ReferenceKind::Weak) };
        // SAFETY: `h2` is a live rooted flat header in `gc1`.
        let w2 = unsafe { FlatWeak::new(Arc::downgrade(&gc1), h2, ReferenceKind::Weak) };
        // SAFETY: `h3` is a live rooted flat header in `gc2`.
        let w3 = unsafe { FlatWeak::new(Arc::downgrade(&gc2), h3, ReferenceKind::Weak) };
        // SAFETY: null target header is explicitly allowed by `FlatWeak::new`.
        let w3_cleared = unsafe {
            FlatWeak::new(
                Arc::downgrade(&gc2),
                std::ptr::null_mut(),
                ReferenceKind::Weak,
            )
        };
        // SAFETY: null target header is explicitly allowed by `FlatWeak::new`.
        let w_null = unsafe {
            FlatWeak::new(
                Arc::downgrade(&gc1),
                std::ptr::null_mut(),
                ReferenceKind::Weak,
            )
        };

        assert!(!w1a.is_cleared());
        assert!(w_null.is_cleared());
        assert!(w1a.refers_to(h1));
        assert!(!w1a.refers_to(h2));
        assert!(!w1a.refers_to(std::ptr::null_mut()));
        assert!(w_null.refers_to(std::ptr::null_mut()));
        assert!(!w_null.refers_to(h1));

        // Same collector comparisons.
        assert!(w1a.same_target(&w1b));
        assert!(!w1a.same_target(&w2));
        assert!(!w1a.same_target(&w_null));

        // Distinct collector comparisons.
        assert!(!w1a.same_target(&w3));
        assert!(!w_null.same_target(&w3));
        assert!(w_null.same_target(&w3_cleared));

        // Dropped/detached collector cases: (Some, None), (None, Some), (None, None).
        // SAFETY: `h1` remains live and rooted until the end of this test.
        let w_dead_live = unsafe { FlatWeak::new(Weak::new(), h1, ReferenceKind::Weak) };
        // SAFETY: null target header is explicitly allowed by `FlatWeak::new`.
        let w_dead_cleared =
            unsafe { FlatWeak::new(Weak::new(), std::ptr::null_mut(), ReferenceKind::Weak) };
        assert!(!w1a.same_target(&w_dead_cleared));
        assert!(w_null.same_target(&w_dead_cleared));
        assert!(!w_dead_cleared.same_target(&w1a));
        assert!(w_dead_cleared.same_target(&w_null));
        assert!(w_dead_cleared.same_target(&w_dead_cleared));
        assert!(!w_dead_live.same_target(&w_dead_cleared));
        w_dead_live.clear();
        assert!(w_dead_live.same_target(&w_dead_cleared));

        w1a.clear();
        assert!(w1a.is_cleared());
        assert!(!w1a.refers_to(h1));
        assert!(w1a.refers_to(std::ptr::null_mut()));
        assert!(w1a.same_target(&w_null));

        gc1.unroot_flat_header(r1, h1);
        gc1.unroot_flat_header(r2, h2);
        gc2.unroot_flat_header(r3, h3);
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn test_gc_weak_trace_debug_owner_fallback_and_type_mismatch() {
        let gc = GarbageCollector::new();
        let target = Gc::new(&gc, 123u32);
        let weak = GcWeak::new(&target, ReferenceKind::Weak, 0);
        assert!(format!("{:?}", weak.slot).contains("WeakSlot"));
        assert!(!<GcWeak<u32> as Trace>::may_contain_gc_references());
        assert!(!weak.needs_write_barrier());
        weak.trace(&gc);
        assert!(weak.upgrade().is_some());

        // set_owner with an address outside the arena falls back to payload-to-header arithmetic
        // (uses exposed provenance, so skipped under Miri strict provenance); also exercise the
        // arena-backed owner path everywhere.
        let owner = Gc::new(&gc, 999u32);
        weak.set_owner(owner.as_ptr() as usize);
        weak.set_owner(0);
        #[cfg(not(miri))]
        {
            let fake = [0u128; 2];
            let payload_addr = (fake.as_ptr() as usize) + crate::HEADER_SIZE;
            let weak_fallback = GcWeak::new(&target, ReferenceKind::Weak, payload_addr);
            assert!(weak_fallback.refers_to(&target));
            weak_fallback.set_owner(0);
            weak.set_owner(payload_addr);
            weak.set_owner(0);
        }

        // Cover `GcWeak::clear`, `FlatWeak::clear`, `FlatWeak::same_target`, and
        // `FlatWeak::write_barrier_overwrite` when the owning collector has been dropped.
        let dead_gc =
            GarbageCollector::with_config(crate::Configuration::builder().threads(0).build());
        let dead_target = Gc::new(&dead_gc, 55u32).into_rooted();
        let dead_weak = GcWeak::new(&dead_target, ReferenceKind::Weak, 0);
        // SAFETY: null target is explicitly allowed by `FlatWeak::new`.
        let dead_flat_a = unsafe {
            FlatWeak::new(
                Arc::downgrade(&dead_gc),
                std::ptr::null_mut(),
                ReferenceKind::Weak,
            )
        };
        // SAFETY: null target is explicitly allowed by `FlatWeak::new`.
        let dead_flat_b = unsafe {
            FlatWeak::new(
                Arc::downgrade(&dead_gc),
                std::ptr::null_mut(),
                ReferenceKind::Weak,
            )
        };
        drop(dead_target);
        drop(dead_gc);
        assert!(dead_weak.upgrade().is_none());
        dead_weak.clear();
        assert!(dead_weak.is_cleared());
        dead_flat_a.write_barrier_overwrite();
        assert!(dead_flat_a.same_target(&dead_flat_b));
        dead_flat_a.clear();
        // SAFETY: null target is explicitly allowed by `FlatWeak::new`.
        let live_flat_null = unsafe {
            FlatWeak::new(
                Arc::downgrade(&gc),
                std::ptr::null_mut(),
                ReferenceKind::Weak,
            )
        };
        assert!(live_flat_null.same_target(&dead_flat_a));
        assert!(dead_flat_a.same_target(&live_flat_null));
        assert!(live_flat_null.refers_to(std::ptr::null_mut()));

        // GcWeak<u64> pointing at a u32 header returns None on type mismatch, and null header returns None.
        let wrong_type: GcWeak<u64> = GcWeak {
            collector: Arc::downgrade(&gc),
            slot: Arc::clone(&weak.slot),
            marker: PhantomData,
        };
        assert!(wrong_type.upgrade().is_none());

        let null_slot = Arc::new(WeakSlot {
            target: AtomicPtr::new(std::ptr::null_mut()),
            owner: AtomicPtr::new(std::ptr::null_mut()),
            kind: ReferenceKind::Weak,
            cleared: AtomicBool::new(false),
            enqueued: AtomicBool::new(false),
            target_old: AtomicBool::new(false),
        });
        let null_weak: GcWeak<u32> = GcWeak {
            collector: Arc::downgrade(&gc),
            slot: Arc::clone(&null_slot),
            marker: PhantomData,
        };
        assert!(null_weak.upgrade().is_none());

        // FlatWeak with cleared==false and null target hits null guard in upgrade_rooted.
        let flat_null = FlatWeak {
            collector: Arc::downgrade(&gc),
            slot: null_slot,
        };
        assert!(flat_null.upgrade_rooted().is_none());

        // FlatWeak::shade_for_satb during active SATB: live and cleared paths.
        let tid = gc.register_type(crate::TypeDescriptor {
            kind: crate::FlatObjectKind::Instance,
            instance_size: 32,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 0,
            klass_owner: None,
        });
        let (h, r) = gc.alloc_flat_zeroed_rooted(32, tid, 0, 0).expect("alloc");
        // SAFETY: `h` is live and rooted in `gc`.
        let fw = unsafe { FlatWeak::new(Arc::downgrade(&gc), h, ReferenceKind::Weak) };
        gc.request_collection(crate::CollectionKind::Full);
        while !gc.satb_is_active() {
            if gc.step() {
                break;
            }
        }
        fw.shade_for_satb();
        fw.write_barrier_overwrite();
        fw.clear();
        fw.shade_for_satb();
        gc.collect_full().expect("finish cycle");
        gc.unroot_flat_header(r, h);
    }
}
