use super::{
    CollectionKind, CycleStage, FlatReferencePtr, GarbageCollector, PendingReference, Trace, lock,
};
use crate::error::{Error, Result};
use crate::gc::Gc;
use crate::handles::GlobalRootSlot;
use crate::header::{HEADER_SIZE, ObjectHeader, rust_type_matches};
use crate::weak::{ReferenceKind, WeakSlot};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, MutexGuard};
use std::task::{Context, Poll, Waker};

impl GarbageCollector {
    /// Registers a newly allocated flat `java.lang.ref.Reference` subclass instance.
    #[inline]
    pub fn register_flat_reference(&self, header: *mut ObjectHeader) {
        if !header.is_null() {
            lock(&self.flat_refs).push(FlatReferencePtr(header));
        }
    }

    /// Reads `Reference.referent` at `referent_offset` with SATB resurrection barrier and
    /// synchronization against concurrent reference clearing (`execute_ref_process`).
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn read_referent_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
    ) -> *mut ObjectHeader {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return slot.load(Ordering::Acquire);
        }
        let _guard = lock(&self.reference_lock);
        let referent = slot.load(Ordering::Acquire);
        if !referent.is_null() {
            self.shade_for_resurrection(referent);
        }
        referent
    }

    /// Tests `Reference.refersTo(candidate)` without resurrecting the referent.
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn refers_to_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
        candidate: *mut ObjectHeader,
    ) -> bool {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return slot.load(Ordering::Acquire) == candidate;
        }
        let _guard = lock(&self.reference_lock);
        slot.load(Ordering::Acquire) == candidate
    }

    /// Writes `Reference.referent` at `referent_offset` (constructor init or `clear0`),
    /// synchronizing with `execute_ref_process` when concurrent GC is active.
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn write_referent_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
        new_val: *mut ObjectHeader,
    ) {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        if self.satb_active.load(Ordering::Acquire) != 0 {
            let _guard = lock(&self.reference_lock);
            slot.store(new_val, Ordering::Release);
            if !new_val.is_null() {
                let slot_addr = (ref_obj as usize).saturating_add(referent_offset);
                // SAFETY: `ref_obj` is a live managed object in this arena.
                unsafe {
                    self.arena.mark_card_for_addr(ref_obj, slot_addr);
                }
            }
        } else {
            slot.store(new_val, Ordering::Release);
            if !new_val.is_null() {
                let slot_addr = (ref_obj as usize).saturating_add(referent_offset);
                // SAFETY: `ref_obj` is a live managed object in this arena.
                unsafe {
                    self.arena.mark_card_for_addr(ref_obj, slot_addr);
                }
            }
        }
    }

    /// Atomically compares and exchanges `Reference.referent` at `referent_offset`,
    /// synchronizing with `execute_ref_process` when concurrent GC is active.
    ///
    /// Returns `Ok(old_val)` on swap success. When `shade_witness_on_fail` is `true` and
    /// concurrent marking is active, a non-null witness observed on mismatch is shaded under
    /// `reference_lock` (matching [`Self::read_referent_barrier`]).
    ///
    /// # Errors
    /// Returns `Err(actual_val)` containing the observed current referent pointer if the slot did
    /// not match `expected`.
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn compare_exchange_referent_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
        expected: *mut ObjectHeader,
        new_val: *mut ObjectHeader,
        shade_witness_on_fail: bool,
    ) -> std::result::Result<*mut ObjectHeader, *mut ObjectHeader> {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        let do_cas = |satb_active: bool| {
            match slot.compare_exchange(expected, new_val, Ordering::SeqCst, Ordering::Acquire) {
                Ok(old_val) => {
                    if !new_val.is_null() {
                        let slot_addr = (ref_obj as usize).saturating_add(referent_offset);
                        // SAFETY: `ref_obj` is a live managed object in this arena.
                        unsafe {
                            self.arena.mark_card_for_addr(ref_obj, slot_addr);
                        }
                    }
                    Ok(old_val)
                }
                Err(actual_val) => {
                    if satb_active && shade_witness_on_fail && !actual_val.is_null() {
                        self.shade_for_resurrection(actual_val);
                    }
                    Err(actual_val)
                }
            }
        };
        if self.satb_active.load(Ordering::Acquire) != 0 {
            let _guard = lock(&self.reference_lock);
            do_cas(true)
        } else {
            do_cas(false)
        }
    }

    /// Acquires `reference_lock` only once `mark_queue` is completely drained while holding
    /// `reference_lock`, eliminating the window where a referent newly shaded via
    /// `GcWeak::upgrade`, `FlatWeak::upgrade_rooted`, or `read_referent_barrier` leaves its
    /// transitive children unmarked when reference clearing inspects `Soft`/`Weak`/`Phantom`
    /// referents.
    ///
    /// Never blocks on a contended `cell::RwLock` while holding `reference_lock` (releasing
    /// `reference_lock` before retrying if non-blocking tracing reports `Busy`), preventing any
    /// lock-order inversion with mutators holding `cell::RwLock::write() -> GcWeak::clear()`.
    fn acquire_ref_lock_with_drained_marks(
        &self,
        kind: CollectionKind,
        cycle_id: u64,
    ) -> Option<MutexGuard<'_, ()>> {
        loop {
            if !self.drain_mark_queue(kind, cycle_id, true) {
                return None;
            }
            if !self.drain_class_unloading_fixpoint(kind, cycle_id, true) {
                return None;
            }
            let ref_guard = lock(&self.reference_lock);
            // Non-blocking drain (`force_complete = false`) traces all newly shaded referents
            // and their transitive children (including newly reachable custom loaders/classes)
            // under `reference_lock` without ever blocking on a mutator's `cell::RwLock` guard.
            if self.drain_mark_queue(kind, cycle_id, false)
                && self.drain_class_unloading_fixpoint(kind, cycle_id, false)
            {
                return Some(ref_guard);
            }
            drop(ref_guard);
            #[cfg(not(target_family = "wasm"))]
            std::thread::yield_now();
        }
    }

    /// Exact 5-step Java Reference Processor (`Soft -> Weak -> Final -> Tentative Enqueue -> Phantom`).
    #[expect(clippy::too_many_lines, reason = "five ordered Java reference phases")]
    pub(super) fn execute_ref_process(&self, kind: CollectionKind, cycle_id: u64) {
        let phase_start = crate::diagnostics::now();
        let mut examined = 0usize;
        let mut woke_waiters = false;

        let mut tentative_enqueues: Vec<(Arc<WeakSlot>, *mut ObjectHeader)> = Vec::new();
        let mut flat_tentative_enqueues: Vec<*mut ObjectHeader> = Vec::new();
        let live_slots: Vec<Arc<WeakSlot>>;
        let live_flat_refs: Vec<(*mut ObjectHeader, ReferenceKind, usize)>;
        let mut final_marked_any = false;

        // Scope 1: Acquire `reference_lock` with `mark_queue` fully drained under the lock so
        // every referent upgraded via `GcWeak::upgrade` / `read_referent_barrier` has all of its
        // transitive children marked before Soft/Weak clearing runs.
        {
            let Some(_ref_guard) = self.acquire_ref_lock_with_drained_marks(kind, cycle_id) else {
                return;
            };
            live_slots = {
                let mut guard = lock(&self.weak_slots);
                let mut active = Vec::with_capacity(guard.len());
                guard.retain(|weak| {
                    if let Some(slot) = weak.upgrade() {
                        active.push(slot);
                        true
                    } else {
                        false
                    }
                });
                active
            };
            live_flat_refs = {
                let guard = lock(&self.flat_refs);
                guard
                    .iter()
                    .filter_map(|entry| {
                        let ptr = entry.0;
                        if ptr.is_null() {
                            return None;
                        }
                        // SAFETY: `flat_refs` only holds headers not yet swept.
                        let type_id = unsafe { (&*ptr).type_id };
                        let desc = self.types.get(type_id)?;
                        let ref_kind = desc.reference_kind?;
                        let ref_off = desc.referent_offset as usize;
                        if ref_off < HEADER_SIZE {
                            return None;
                        }
                        Some((ptr, ref_kind, ref_off))
                    })
                    .collect()
            };

            // Step 1: Soft & Weak clearing (precedes Finalization!).
            for slot in &live_slots {
                if !matches!(slot.kind, ReferenceKind::Soft | ReferenceKind::Weak) {
                    continue;
                }
                if slot.cleared.load(Ordering::Acquire) {
                    continue;
                }
                if kind == CollectionKind::Young && slot.target_old.load(Ordering::Acquire) {
                    continue;
                }
                let target = slot.target.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    slot.cleared.store(true, Ordering::Release);
                    slot.target.store(std::ptr::null_mut(), Ordering::Release);
                    let owner = slot.owner.load(Ordering::Acquire);
                    if !owner.is_null() && !slot.enqueued.load(Ordering::Acquire) {
                        tentative_enqueues.push((slot.clone(), owner));
                    }
                }
            }
            for &(ref_obj, ref_kind, ref_off) in &live_flat_refs {
                if !matches!(ref_kind, ReferenceKind::Soft | ReferenceKind::Weak) {
                    continue;
                }
                // SAFETY: `ref_obj` is a valid flat Reference header with pointer field at `ref_off`.
                let slot = unsafe {
                    &*ref_obj
                        .cast::<u8>()
                        .add(ref_off)
                        .cast::<AtomicPtr<ObjectHeader>>()
                };
                let target = slot.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    slot.store(std::ptr::null_mut(), Ordering::Release);
                    // SAFETY: `ref_obj` is live until Sweep.
                    if unsafe { !(&*ref_obj).is_ref_enqueued() } {
                        flat_tentative_enqueues.push(ref_obj);
                    }
                }
            }

            // Step 2: Final references retain their referent until explicitly cleared and
            // enqueue their owner once the referent becomes finalizer-reachable.
            for slot in &live_slots {
                if slot.kind != ReferenceKind::Final || slot.cleared.load(Ordering::Acquire) {
                    continue;
                }
                if kind == CollectionKind::Young && slot.target_old.load(Ordering::Acquire) {
                    continue;
                }
                let target = slot.target.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    self.mark_header(target, kind, cycle_id);
                    final_marked_any = true;
                    let owner = slot.owner.load(Ordering::Acquire);
                    if !owner.is_null() && !slot.enqueued.load(Ordering::Acquire) {
                        tentative_enqueues.push((slot.clone(), owner));
                    }
                }
            }
            for &(ref_obj, ref_kind, ref_off) in &live_flat_refs {
                if ref_kind != ReferenceKind::Final {
                    continue;
                }
                // SAFETY: `ref_obj` is a valid flat Reference header with pointer field at `ref_off`.
                let slot = unsafe {
                    &*ref_obj
                        .cast::<u8>()
                        .add(ref_off)
                        .cast::<AtomicPtr<ObjectHeader>>()
                };
                let target = slot.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    self.mark_header(target, kind, cycle_id);
                    final_marked_any = true;
                    // SAFETY: `ref_obj` is live until Sweep.
                    if unsafe { !(&*ref_obj).is_ref_enqueued() } {
                        flat_tentative_enqueues.push(ref_obj);
                    }
                }
            }
        }

        if final_marked_any {
            let _ = self.drain_mark_queue(kind, cycle_id, true);
            let _ = self.drain_class_unloading_fixpoint(kind, cycle_id, true);
        }

        // Scope 2: Re-acquire `reference_lock` with `mark_queue` drained under the lock before
        // enqueueing reachable Soft/Weak/Final owners and processing Phantom references.
        // If the current thread holds a `cell::RwLock` guard preventing a full drain, still
        // acquire `reference_lock` so tentative enqueues from Scope 1 are never lost.
        let mut phantom_retained_any = false;
        {
            let _ref_guard = self
                .acquire_ref_lock_with_drained_marks(kind, cycle_id)
                .unwrap_or_else(|| lock(&self.reference_lock));
            // Step 3: Enqueue tentative Soft/Weak/Final owners that are now reachable
            // (either strongly OR via Finalization!).
            for (slot, owner) in tentative_enqueues {
                if self.is_live_for_cycle(owner, kind, cycle_id)
                    && slot
                        .enqueued
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    let root_slot = self.insert_global_root(owner);
                    lock(&self.pending_refs).push_back(PendingReference { owner, root_slot });
                    woke_waiters = true;
                }
            }
            for ref_obj in flat_tentative_enqueues {
                if self.is_live_for_cycle(ref_obj, kind, cycle_id)
                    // SAFETY: `ref_obj` is live in this cycle.
                    && unsafe { (&*ref_obj).try_set_ref_enqueued() }
                {
                    let root_slot = self.insert_global_root(ref_obj);
                    lock(&self.pending_refs).push_back(PendingReference {
                        owner: ref_obj,
                        root_slot,
                    });
                    woke_waiters = true;
                }
            }

            // Step 4: Phantom & PhantomRetained references follow finalization.
            for slot in &live_slots {
                if !matches!(
                    slot.kind,
                    ReferenceKind::Phantom | ReferenceKind::PhantomRetained
                ) || slot.cleared.load(Ordering::Acquire)
                {
                    continue;
                }
                if kind == CollectionKind::Young && slot.target_old.load(Ordering::Acquire) {
                    continue;
                }
                let target = slot.target.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    if slot.kind == ReferenceKind::Phantom {
                        slot.cleared.store(true, Ordering::Release);
                        slot.target.store(std::ptr::null_mut(), Ordering::Release);
                    } else {
                        // Java 8 PhantomRetained keeps referent alive until explicit `clear()`.
                        self.mark_header(target, kind, cycle_id);
                        phantom_retained_any = true;
                    }
                    let owner = slot.owner.load(Ordering::Acquire);
                    if !owner.is_null()
                        && self.is_live_for_cycle(owner, kind, cycle_id)
                        && slot
                            .enqueued
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        let root_slot = self.insert_global_root(owner);
                        lock(&self.pending_refs).push_back(PendingReference { owner, root_slot });
                        woke_waiters = true;
                    }
                }
            }
            for &(ref_obj, ref_kind, ref_off) in &live_flat_refs {
                if !matches!(
                    ref_kind,
                    ReferenceKind::Phantom | ReferenceKind::PhantomRetained
                ) {
                    continue;
                }
                // SAFETY: `ref_obj` is a valid flat Reference header with pointer field at `ref_off`.
                let slot = unsafe {
                    &*ref_obj
                        .cast::<u8>()
                        .add(ref_off)
                        .cast::<AtomicPtr<ObjectHeader>>()
                };
                let target = slot.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    if ref_kind == ReferenceKind::Phantom {
                        slot.store(std::ptr::null_mut(), Ordering::Release);
                    } else {
                        self.mark_header(target, kind, cycle_id);
                        phantom_retained_any = true;
                    }
                    if self.is_live_for_cycle(ref_obj, kind, cycle_id)
                        // SAFETY: `ref_obj` is live in this cycle.
                        && unsafe { (&*ref_obj).try_set_ref_enqueued() }
                    {
                        let root_slot = self.insert_global_root(ref_obj);
                        lock(&self.pending_refs).push_back(PendingReference {
                            owner: ref_obj,
                            root_slot,
                        });
                        woke_waiters = true;
                    }
                }
            }
        }
        if phantom_retained_any {
            let _ = self.drain_mark_queue(kind, cycle_id, true);
            let _ = self.drain_class_unloading_fixpoint(kind, cycle_id, true);
        }

        if woke_waiters {
            let wakers: Vec<Waker> = lock(&self.pending_wakers).drain(..).collect();
            for waker in wakers {
                waker.wake();
            }
        }

        // Close mark-barrier admission and finish draining every admitted barrier's transitive
        // closure BEFORE pruning `flat_refs`, `foreign_slots`, and classifying unreachable
        // unloadable classes/loaders so no late-shaded surviving object can ever be unloaded.
        if !self.close_mark_barriers(kind, cycle_id) {
            return;
        }

        if kind == CollectionKind::Full && self.has_class_unloading_hooks.load(Ordering::Acquire) {
            let hooks: Vec<Arc<dyn super::ClassUnloadingHook>> = self
                .class_unloading_hooks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let is_live = |hdr: *mut ObjectHeader| self.is_live_for_cycle(hdr, kind, cycle_id);
            for hook in hooks {
                hook.on_full_mark_complete(cycle_id, &is_live);
            }
        }

        // Step 5: Prune unreachable flat Reference objects and foreign-slot owners now that
        // mark barriers are closed and all surviving objects for `cycle_id` are definitively marked.
        {
            let mut guard = lock(&self.flat_refs);
            guard.retain(|entry| self.is_live_for_cycle(entry.0, kind, cycle_id));
        }
        if self.has_foreign_slots.load(Ordering::Acquire) {
            let mut dropped_foreign = Vec::new();
            {
                let mut guard = lock(&self.foreign_slots);
                guard.retain(|&(owner, _), val| {
                    if self.is_live_for_cycle(owner as *mut ObjectHeader, kind, cycle_id) {
                        true
                    } else {
                        dropped_foreign.push(Arc::clone(val));
                        false
                    }
                });
                if guard.is_empty() {
                    self.has_foreign_slots.store(false, Ordering::Release);
                }
            }
            drop(dropped_foreign);
        }

        if self.config.verify_heap {
            self.verify_heap_post_mark(kind, cycle_id);
        }
        if examined > 0 {
            let mut stats = lock(&self.stats);
            stats.references_examined = stats.references_examined.saturating_add(examined);
        }

        // Prepare recyclable pool rebuild if Full sweep.
        if kind == CollectionKind::Full {
            self.arena.clear_all_recyclable_pools();
        }

        let mut cycle = lock(&self.cycle);
        if let Some(started) = phase_start {
            let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            cycle.ref_process_ns = cycle.ref_process_ns.saturating_add(ns);
            if self.config.diagnostics {
                self.diagnostics.phase_ref_process.record_ns(ns);
            }
        } else if self.config.diagnostics {
            self.diagnostics.phase_ref_process.record_duration(None);
        }
        if cycle.stage == CycleStage::RefProcess {
            cycle.sweeping_started_at = crate::diagnostics::now();
            cycle.stage = CycleStage::Sweeping;
            self.cycle_cv.notify_all();
        }
    }

    pub(crate) fn register_weak_slot(&self, slot: &Arc<WeakSlot>) {
        lock(&self.weak_slots).push(Arc::downgrade(slot));
    }

    pub(crate) fn reference_processing_lock(&self) -> MutexGuard<'_, ()> {
        lock(&self.reference_lock)
    }

    /// Returns true if at least one cleared/finalizable reference owner is queued for transfer.
    #[must_use]
    pub fn has_pending_references(&self) -> bool {
        !lock(&self.pending_refs).is_empty()
    }

    /// Asynchronously waits until at least one pending reference owner is available.
    pub async fn wait_for_pending_references(&self) {
        struct PendingFuture<'a>(&'a GarbageCollector);
        impl Future for PendingFuture<'_> {
            type Output = ();
            fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
                if self.0.has_pending_references() {
                    return Poll::Ready(());
                }
                lock(&self.0.pending_wakers).push(cx.waker().clone());
                if self.0.has_pending_references() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }
        }
        PendingFuture(self).await;
    }

    /// Transfers the next pending flat `java.lang.ref.Reference` owner together with its
    /// owning [`GlobalRootSlot`].
    #[must_use]
    pub fn take_pending_flat_reference(&self) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        let pending = lock(&self.pending_refs).pop_front()?;
        Some((pending.owner, pending.root_slot))
    }

    /// Transfers the next pending reference owner into an owning rooted [`Gc<T>`].
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if the queued owner does not have Rust type `T`.
    pub fn take_pending_reference<T: Trace + 'static>(self: &Arc<Self>) -> Result<Option<Gc<T>>> {
        let Some(pending) = lock(&self.pending_refs).pop_front() else {
            return Ok(None);
        };
        // SAFETY: `pending.root_slot` keeps `pending.owner` alive until after we root it below.
        let type_id = unsafe { (&*pending.owner).type_id };
        if !rust_type_matches::<T>(type_id) {
            self.remove_global_root_with_satb(pending.root_slot, pending.owner);
            return Err(Error::InvalidPointer(
                "pending reference owner type mismatch".to_owned(),
            ));
        }
        let rooted = Gc::from_live_header_rooted(self, pending.owner);
        self.remove_global_root_with_satb(pending.root_slot, pending.owner);
        Ok(Some(rooted))
    }
}
