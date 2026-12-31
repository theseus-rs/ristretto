use super::{
    BarrierState, ChunkWork, CollectionKind, GarbageCollector, HandlePtr, MARK_BARRIERS_SWEEPING,
    Trace, lock,
};
use crate::arena::{BLOCK_MASK, BlockHeader, DropEntry, GEN_OLD, ValidatedHeader};
use crate::gc::Gc;
use crate::handles::GlobalRootSlot;
use crate::header::{HEADER_SIZE, HeapRef, ObjectHeader};
use crate::identity::ObjectId;
use crate::root_guard::GcRootGuard;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

enum SweepLiveness {
    Live,
    Dead,
    StaleCycle,
}

impl GarbageCollector {
    /// Combined generational card-mark + SATB pre-write barrier for flat JVM reference stores.
    ///
    /// Call right before or alongside overwriting a reference slot at `slot_addr` inside `owner`
    /// whose previous value was `old_ref`.
    #[inline]
    pub fn write_barrier_ref(&self, owner: HeapRef, slot_addr: usize, old_ref: HeapRef) {
        if !owner.is_null() {
            // SAFETY: `owner` is a live managed object reference.
            unsafe {
                self.arena.mark_card_for_addr(owner.0, slot_addr);
            }
        }
        self.satb_record_if_active(old_ref.0);
    }

    /// Marks the generational card range covering `[owner + start_offset .. owner + end_offset)`.
    ///
    /// # Safety
    /// `owner` must point to a valid live object in this collector.
    #[inline]
    pub unsafe fn write_barrier_range(
        &self,
        owner: *mut ObjectHeader,
        start_offset: usize,
        end_offset: usize,
    ) {
        // SAFETY: caller guarantees `owner` is a live object in this arena.
        unsafe {
            self.arena
                .mark_card_range_for_addr(owner, start_offset, end_offset);
        }
    }

    /// Returns true if SATB concurrent marking is currently active.
    #[inline]
    #[must_use]
    pub fn satb_is_active(&self) -> bool {
        self.satb_active.load(Ordering::Acquire) != 0
    }

    /// SATB/incremental-update write barrier for off-heap VM metadata slots (such as unloadable
    /// class static fields, protection domains, constant-pool caches, and class-loader tables).
    ///
    /// No-op when concurrent marking is idle; shades both `old_ref` and `new_ref` when marking
    /// is active so neither overwritten nor newly installed references can be missed.
    #[inline]
    pub fn write_barrier_off_heap(&self, old_ref: *mut ObjectHeader, new_ref: *mut ObjectHeader) {
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return;
        }
        self.satb_record_if_active(old_ref);
        self.satb_record_if_active(new_ref);
    }

    /// Shades a live flat `ObjectHeader` if concurrent marking is currently active.
    #[inline]
    pub fn shade_flat_header(&self, header: *mut ObjectHeader) {
        if self.satb_active.load(Ordering::Acquire) != 0 {
            self.satb_record_if_active(header);
        }
    }

    /// Shades the unloadable mirror header(s) associated with `type_id` when a flat instance or
    /// array of an unloadable class is allocated concurrently during a Full GC.
    #[inline]
    pub(super) fn shade_type_mirror_if_unloadable(&self, type_id: u32) {
        if let Some(entry) = self.types.get_compiled(type_id)
            && entry.is_unloadable.load(Ordering::Acquire)
        {
            let mirror = entry.mirror_header.load(Ordering::Acquire);
            if !mirror.is_null() {
                self.satb_record_if_active(mirror);
            }
            let base = entry.base_mirror_header.load(Ordering::Acquire);
            if !base.is_null() && base != mirror {
                self.satb_record_if_active(base);
            }
        }
    }

    /// Inserts a global root for a live flat JVM object header.
    #[inline]
    #[must_use]
    pub fn root_flat_header(&self, header: *mut ObjectHeader) -> GlobalRootSlot {
        self.insert_global_root(header)
    }

    /// Removes a global root for a flat JVM object header (with SATB barrier if marking).
    #[inline]
    pub fn unroot_flat_header(&self, slot: GlobalRootSlot, header: *mut ObjectHeader) {
        self.remove_global_root_with_satb(slot, header);
    }

    /// Returns `true` if the current OS thread holds an active, non-retired `MutatorSlot`
    /// attach guard registered with this collector's handshake coordinator (so a concurrent
    /// [`Self::execute_fence_handshake`] cannot complete before the current synchronous call returns).
    #[inline]
    #[must_use]
    pub fn is_current_thread_attached(&self) -> bool {
        let Some(slot_ptr) = crate::handshake::current_attached_slot() else {
            return false;
        };
        // SAFETY: `current_attached_slot` only returns a non-null pointer while an active
        // `AttachGuard` keeps the owning `MutatorSlot` alive higher on this OS thread's stack.
        let slot = unsafe { &*slot_ptr };
        !slot.retired.load(Ordering::Acquire)
            && slot.coordinator_addr() == std::ptr::from_ref(&self.handshake) as usize
    }

    /// Synchronizes with all currently attached mutator threads via a thread-local memory fence
    /// handshake (detaching the calling thread first if attached so concurrent callers never
    /// deadlock). Used by CHA invalidation to establish a global happens-before boundary before
    /// newly linked subclasses can be instantiated.
    #[cold]
    pub fn execute_fence_handshake(&self) {
        self.handshake
            .detach_current_mutator_while(|| self.handshake.execute_fence_handshake());
    }

    /// Revokes any biased-lock ownership stored in `header`'s mark word (`BIAS_OWNER_MASK != 0`),
    /// transitioning an unheld biased header cleanly back to unbiased unlocked (`00`) after a
    /// thread-local fence handshake guarantees the former owner has either exited or inflated
    /// the monitor. Preserves `HASH_BIT` and `ID_HASH_MASK` untouched.
    ///
    /// Returns `true` if a biased owner was observed and subjected to revocation, or `false` if
    /// the header was already unbiased.
    ///
    /// # Safety
    /// `header` must point to a valid live object allocated in this collector.
    #[cold]
    pub unsafe fn revoke_biased_lock(&self, header: *const ObjectHeader) -> bool {
        use crate::header::{BIAS_OWNER_MASK, LOCK_MASK, THIN_CONTENDED_BITS, THIN_LOCK_BIT};

        // SAFETY: caller guarantees `header` is live.
        let mw = unsafe { &(*header).mark_word };
        let initial = mw.load(Ordering::Acquire);
        if (initial & BIAS_OWNER_MASK) == 0 {
            return false;
        }
        // Detach the calling thread's active MutatorSlot (if any) BEFORE acquiring
        // `bias_revoke_lock` or running `execute_fence_handshake` so two concurrent revokers (or
        // a revoker racing a GC handshake) can never AB-BA deadlock while attached.
        self.handshake.detach_current_mutator_while(|| {
            let _guard = self
                .bias_revoke_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut word = mw.load(Ordering::Acquire);
            let owner_bits = loop {
                let cur_owner = word & BIAS_OWNER_MASK;
                if cur_owner == 0 {
                    return false;
                }
                match word & LOCK_MASK {
                    THIN_LOCK_BIT => {
                        let next = (word & !LOCK_MASK) | THIN_CONTENDED_BITS;
                        match mw.compare_exchange_weak(
                            word,
                            next,
                            Ordering::SeqCst,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => break cur_owner,
                            Err(observed) => word = observed,
                        }
                    }
                    THIN_CONTENDED_BITS => break cur_owner,
                    _ => return false,
                }
            };
            self.handshake.execute_fence_handshake();
            // Because `bias_revoke_lock` serializes all biased `01 -> 11` transitions (and
            // `try_inflate_header_sync` never sets `11` on biased headers), observing the exact
            // same `owner_bits` still in `THIN_CONTENDED_BITS` after `execute_fence_handshake`
            // proves the owner was not holding this lock and no ABA re-bias occurred.
            let mut after = mw.load(Ordering::Acquire);
            while (after & BIAS_OWNER_MASK) == owner_bits
                && (after & LOCK_MASK) == THIN_CONTENDED_BITS
            {
                let unbiased = after & !(LOCK_MASK | BIAS_OWNER_MASK);
                match mw.compare_exchange_weak(after, unbiased, Ordering::AcqRel, Ordering::Acquire)
                {
                    Ok(_) => return true,
                    Err(observed) => after = observed,
                }
            }
            true
        })
    }

    /// Returns or lazily assigns the stable 36-bit [`ObjectId`] stored inside `header`'s mark word.
    ///
    /// # Safety
    /// `header` must point to a valid live object allocated in this collector.
    #[inline]
    #[must_use]
    pub unsafe fn flat_object_identity(&self, header: *mut ObjectHeader) -> ObjectId {
        // SAFETY: caller guarantees `header` is live.
        let hdr = unsafe { &*header };
        let raw =
            hdr.get_or_init_id(|| ObjectId::allocate().map_or(1, |id| id.to_i64().cast_unsigned()));
        ObjectId::from_i64(raw.cast_signed())
    }

    /// Registers `header` in the cold numeric handle index and returns its stable `i64` handle.
    ///
    /// # Safety
    /// `header` must point to a valid live object allocated in this collector.
    pub unsafe fn register_flat_handle(&self, header: *mut ObjectHeader) -> i64 {
        // SAFETY: caller guarantees `header` is live.
        let id = unsafe { self.flat_object_identity(header) };
        self.register_handle(id, header);
        id.to_i64()
    }

    /// Resolves a numeric handle previously created by [`Self::register_flat_handle`],
    /// returning a newly rooted `(*mut ObjectHeader, GlobalRootSlot)` if still live.
    #[must_use]
    pub fn lookup_flat_handle(&self, handle: i64) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        if handle == 0 {
            return None;
        }
        let id = ObjectId::from_i64(handle);
        self.try_root_handle(id, |hdr| {
            // Reject Rust `Gc<T>` allocations (`RUST_KIND_BIT` set) so they can never be
            // type-confused with flat JVM objects or arrays sharing `handle_index`.
            !hdr.is_rust_gc() && hdr.type_id != 0 && self.types().get(hdr.type_id).is_some()
        })
    }

    /// Validates a raw heap `ObjectHeader` address and roots it as a live flat JVM object or array.
    ///
    /// Returns `None` if `address` is zero, unaligned, does not refer to an active allocation
    /// header in this collector, refers to a Rust `Gc<T>` allocation rather than a flat JVM
    /// object, or has an unrecognized `TypeTable` ID.
    #[must_use]
    pub fn try_root_live_flat_header(
        &self,
        address: usize,
    ) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        self.try_root_header_addr(address, None, |hdr| {
            !hdr.is_rust_gc() && hdr.type_id != 0 && self.types().get(hdr.type_id).is_some()
        })
    }

    /// Resolves `id` in `handle_index` and atomically validates + roots the header while holding
    /// `handle_index.read()` so concurrent `destroy_dead_header` / `dealloc_external_los` cannot
    /// drop or free the target between lookup and root registration.
    pub(crate) fn try_root_handle(
        &self,
        id: ObjectId,
        check_header: impl Fn(&ObjectHeader) -> bool,
    ) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        let handles = self
            .handle_index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let header = handles.get(&id)?.0;
        self.try_root_header_addr(header as usize, Some(id), check_header)
    }

    /// Validates a raw payload address and atomically roots its header if live and matching
    /// `check_header`.
    pub(crate) fn try_root_payload_addr(
        &self,
        payload_addr: usize,
        check_header: impl Fn(&ObjectHeader) -> bool,
    ) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        let header_addr = payload_addr.checked_sub(HEADER_SIZE)?;
        self.try_root_header_addr(header_addr, None, check_header)
    }

    fn check_validated_header_in_sweep(
        &self,
        validated: &ValidatedHeader<'_>,
        sweep_cycle_id: u64,
        sweep_kind: CollectionKind,
    ) -> SweepLiveness {
        if sweep_cycle_id == 0 {
            return SweepLiveness::Live;
        }
        let live = match validated {
            ValidatedHeader::ExternalLos(entry) => {
                (sweep_kind == CollectionKind::Young && entry.generation == GEN_OLD)
                    || entry.born_cycle_id >= sweep_cycle_id
                    || entry.marked_cycle_id.load(Ordering::Acquire) == sweep_cycle_id
            }
            #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
            ValidatedHeader::Contiguous(header) => {
                Self::is_live_for_cycle_non_external(*header, sweep_kind, sweep_cycle_id)
            }
            ValidatedHeader::Slab(header) => {
                Self::is_live_for_cycle_non_external(*header, sweep_kind, sweep_cycle_id)
            }
        };
        if live {
            return SweepLiveness::Live;
        }
        // Dekker SeqCst fence against `finish_sweep_and_close_cycle` clearing `SWEEPING` and
        // `begin_cycle_locked` advancing `active_cycle_id` before zeroing `mark_bitmap`:
        // if `sweep_cycle_id` is no longer the active sweeping cycle, the unmarked observation
        // may belong to a newly started cycle whose mark bitmaps were just cleared, so retry.
        std::sync::atomic::fence(Ordering::SeqCst);
        let still_same_sweep =
            (self.active_mark_barriers.load(Ordering::Acquire) & MARK_BARRIERS_SWEEPING) != 0
                && self.active_cycle_id.load(Ordering::Acquire) == sweep_cycle_id;
        if still_same_sweep {
            SweepLiveness::Dead
        } else {
            SweepLiveness::StaleCycle
        }
    }

    /// Validates `header_addr`, verifies optional `expected_id` and `check_header` without
    /// racing against concurrent sweep or `dealloc_external_los`, and atomically roots the header
    /// in `GlobalRoots` (and shades it if concurrent marking is open).
    pub(crate) fn try_root_header_addr(
        &self,
        header_addr: usize,
        expected_id: Option<ObjectId>,
        check_header: impl Fn(&ObjectHeader) -> bool,
    ) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        enum Attempt<'a> {
            Rooted(
                *mut ObjectHeader,
                GlobalRootSlot,
                Option<super::MarkBarrier<'a>>,
            ),
            Retry,
        }

        let matches_header = |header: *mut ObjectHeader| -> bool {
            // SAFETY: caller validated `header` inside an active Immix block/LOS span or locked
            // slab/external-LOS entry and rejected doomed objects when sweeping is active.
            let hdr = unsafe { &*header };
            if let Some(expected) = expected_id {
                let expected_raw = expected.to_i64().cast_unsigned();
                if hdr.existing_id() != Some(expected_raw) {
                    return false;
                }
            }
            check_header(hdr)
        };

        loop {
            let initial_state = self.begin_mark_barrier_or_sweep_state();
            let attempt = self.arena.with_validated_header(header_addr, |validated| {
                let header = validated.header();
                #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
                let is_contiguous = matches!(validated, ValidatedHeader::Contiguous(_));
                #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
                let is_contiguous = false;

                if let BarrierState::Sweeping { cycle_id, kind } = initial_state {
                    match self.check_validated_header_in_sweep(&validated, cycle_id, kind) {
                        SweepLiveness::Live => {}
                        SweepLiveness::Dead => return None,
                        SweepLiveness::StaleCycle => return Some(Attempt::Retry),
                    }
                }
                if !matches_header(header) {
                    return None;
                }
                let slot = self.insert_global_root(header);
                if matches!(initial_state, BarrierState::Marking(_)) {
                    return Some(Attempt::Rooted(header, slot, None));
                }
                let post_state = self.begin_mark_barrier_or_sweep_state();
                if is_contiguous && !(self.arena.is_active_header(header) && matches_header(header))
                {
                    let _ = self.global_roots.remove(slot);
                    return None;
                }
                if let BarrierState::Sweeping { cycle_id, kind } = post_state {
                    match self.check_validated_header_in_sweep(&validated, cycle_id, kind) {
                        SweepLiveness::Live => {}
                        SweepLiveness::Dead => {
                            let _ = self.global_roots.remove(slot);
                            return None;
                        }
                        SweepLiveness::StaleCycle => {
                            let _ = self.global_roots.remove(slot);
                            return Some(Attempt::Retry);
                        }
                    }
                }
                let late = match post_state {
                    BarrierState::Marking(guard) => Some(guard),
                    BarrierState::Idle | BarrierState::Sweeping { .. } => None,
                };
                Some(Attempt::Rooted(header, slot, late))
            })?;

            match attempt {
                Attempt::Retry => {
                    drop(initial_state);
                }
                Attempt::Rooted(header, slot, late_barrier) => {
                    if matches!(initial_state, BarrierState::Marking(_)) || late_barrier.is_some() {
                        self.enqueue_mark_root(header);
                    }
                    drop(late_barrier);
                    drop(initial_state);
                    return Some((header, slot));
                }
            }
        }
    }

    #[inline]
    pub(crate) fn satb_record_if_active(&self, header: *mut ObjectHeader) {
        if !header.is_null()
            && let Some(_barrier) = self.begin_mark_barrier()
        {
            self.satb_record_slow(header);
        }
    }

    #[cold]
    fn satb_record_slow(&self, header: *mut ObjectHeader) {
        let barrier_start = self.diagnostics_timestamp();
        let cycle_id = self.active_cycle_id.load(Ordering::Acquire);
        if cycle_id == 0 {
            return;
        }
        let is_full = self.active_kind.load(Ordering::Acquire) != 0;
        // Fast lock-free G1-TAMS & already-marked pre-filter: skips 99%+ of overwritten
        // newborn Immix/LOS objects and old-gen objects during Young GC without touching
        // `satb_buf` or `mark_queue`!
        // SAFETY: `header` is non-null and currently referenced from the overwritten slot.
        let hdr = unsafe { &*header };
        if !is_full && hdr.is_old() {
            return;
        }
        if !hdr.is_los() {
            // SAFETY: non-LOS object lives in a 64 KiB-aligned Immix block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is valid while `header` is live.
            let blk_ref = unsafe { &*blk };
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id
                || blk_ref.is_granule_marked((header as usize) & BLOCK_MASK)
            {
                return;
            }
        } else if !hdr.is_external_los() {
            // SAFETY: Arena LOS header lives inside its 64 KiB-aligned head block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is valid while `header` is live.
            let blk_ref = unsafe { &*blk };
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id
                || blk_ref.los_marked_cycle_id.load(Ordering::Acquire) == cycle_id
            {
                return;
            }
        }

        // Do NOT call `slot.acknowledge_self()` here: `satb_record_slow` runs from `Drop`
        // (e.g. `GcObject::drop`) and heap write barriers, which may execute while the mutator
        // holds VM locks (such as `Thread::stack.write()` during `run_sync_interpreter`). Invoking
        // `frame_root_scanner` from inside a write barrier or destructor would self-deadlock on
        // non-reentrant VM locks. Handshakes are serviced at explicit safepoint polls and TLAB
        // slow paths outside VM locks.
        //
        // Mark & enqueue directly rather than buffering in `slot.satb_buffer`:
        // `mark_header` is lock-free when already marked (or old during Young), and direct
        // publication guarantees SATB records emitted after `execute_remark`'s handshake
        // (including from detached mutator threads) can never be stranded undrained across Sweep.
        self.enqueue_mark_root(header);
        if self.config.diagnostics {
            self.diagnostics
                .barrier_slow_path
                .record_duration(barrier_start.map(|t| t.elapsed()));
        }
    }

    /// Resurrection/SATB shade barrier called on `GcWeak::upgrade` and handle recovery.
    #[inline]
    pub(crate) fn shade_for_resurrection(&self, header: *mut ObjectHeader) {
        if self.satb_active.load(Ordering::Acquire) != 0 {
            self.satb_record_slow(header);
        }
    }

    /// Marks `owner`'s generational card dirty without pushing redundant owner trace work.
    pub(crate) fn mark_owner_card_dirty(&self, owner: *mut ObjectHeader) {
        if owner.is_null() {
            return;
        }
        // SAFETY: `owner` is a live managed object header.
        unsafe {
            self.arena.mark_card_for_addr(owner, 0);
        }
    }

    /// Called by `cell::RwLock` write-guard unlock to dirty the generational card and,
    /// when changed edges were not individually rooted for SATB demotion, re-gray the owner.
    pub(crate) fn record_owner_mutation_with_barrier(
        &self,
        owner: *mut ObjectHeader,
        record_owner_barrier: bool,
    ) {
        if owner.is_null() {
            return;
        }
        // SAFETY: `owner` is a live managed object header.
        unsafe {
            self.arena.mark_card_for_addr(owner, 0);
        }
        if record_owner_barrier && let Some(_barrier) = self.begin_mark_barrier() {
            let started = self.diagnostics_timestamp();
            self.diagnostics
                .pending_barrier_records
                .fetch_add(1, Ordering::Relaxed);
            // Re-push mutated parent to Lane 2 chunk queue so any unrooted child edge is traced.
            self.work_pool
                .push_global_chunk(ChunkWork::rust_plain(owner));
            if self.config.diagnostics {
                let elapsed = started.map(|t| t.elapsed());
                self.diagnostics.barrier_record.record_duration(elapsed);
                self.diagnostics.barrier_slow_path.record_duration(elapsed);
            }
        }
    }

    #[inline]
    pub(crate) fn insert_global_root(&self, header: *mut ObjectHeader) -> GlobalRootSlot {
        self.global_roots.insert(header)
    }

    #[inline]
    pub(crate) fn remove_global_root_with_satb(
        &self,
        slot: GlobalRootSlot,
        header: *mut ObjectHeader,
    ) {
        self.satb_record_if_active(header);
        let _ = self.global_roots.remove(slot);
    }

    pub(crate) fn register_handle(&self, id: ObjectId, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        // SAFETY: `header` is live while `as_handle_i64` is called on a `Gc<T>`.
        let hdr = unsafe { &*header };
        if !hdr.has_handle_registration() {
            self.handle_index
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, HandlePtr(header));
            // Only register a drop entry for non-LOS POD objects (`!has_drop()`), and only once;
            // objects with `HAS_DROP_BIT` already have a `DropEntry` from allocation!
            if hdr.try_set_handle_registered() && !hdr.is_los() && !hdr.has_drop() {
                // SAFETY: non-LOS object resides inside a 64 KiB Immix block.
                let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
                // SAFETY: `blk` is live.
                unsafe {
                    (&*blk).register_drop_entry(DropEntry {
                        header,
                        charged_bytes: 0,
                    });
                }
            }
        }
    }

    /// Verifies safely (without dereferencing reclaimed memory) that `header` is a currently
    /// live allocation inside this collector matching `expected_id`.
    #[must_use]
    pub(crate) fn is_live_header_with_id(
        &self,
        header: *mut ObjectHeader,
        expected_id: ObjectId,
    ) -> bool {
        if header.is_null() {
            return false;
        }
        let expected = expected_id.to_i64().cast_unsigned();
        self.arena
            .with_validated_header(header as usize, |validated| {
                // SAFETY: `with_validated_header` verified `header` belongs to an active block or
                // locked slab/external-LOS entry.
                let existing = unsafe { (&*validated.header()).existing_id() };
                (existing == Some(expected)).then_some(())
            })
            .is_some()
    }

    /// Registers `root` as a manual global root and returns its removal token ID.
    ///
    /// # Panics
    /// Panics if `root` belongs to a different collector or points to an expired/reclaimed edge.
    #[expect(
        clippy::expect_used,
        reason = "documented panicking contract on expired edge"
    )]
    pub fn add_root<T: Trace>(&self, root: &Gc<T>) -> usize {
        assert!(
            root.belongs_to(self),
            "cannot register root from a foreign collector"
        );
        let (_, slot) = self
            .try_root_header_addr(root.header_ptr() as usize, Some(root.identity()), |hdr| {
                hdr.is_rust_gc()
            })
            .expect("cannot register an expired heap edge as a root");
        slot.as_usize()
    }

    /// Wraps `root` in a new [`GcRootGuard<T>`].
    ///
    /// # Panics
    /// Panics if `root` belongs to a different collector or points to an expired/reclaimed edge.
    #[expect(
        clippy::expect_used,
        reason = "documented panicking contract on expired edge"
    )]
    pub fn create_root_guard<T: Trace>(self: &Arc<Self>, root: Gc<T>) -> GcRootGuard<T> {
        assert!(
            root.belongs_to(self),
            "cannot create root guard for a handle from a foreign collector"
        );
        let (_, slot) = self
            .try_root_header_addr(root.header_ptr() as usize, Some(root.identity()), |hdr| {
                hdr.is_rust_gc()
            })
            .expect("cannot create root guard for an expired heap edge");
        GcRootGuard::new(self.clone(), slot, root)
    }

    /// Removes a manual global root previously registered via [`Self::add_root`].
    pub fn remove_root_by_id(&self, id: usize) {
        let slot = GlobalRootSlot::from_usize(id);
        if let Some(header) = self.global_roots.peek(slot) {
            self.satb_record_if_active(header);
        }
        if let Some(header) = self.global_roots.remove(slot) {
            self.satb_record_if_active(header);
        }
    }

    /// Removes one global root matching `root`'s payload address.
    ///
    /// # Safety
    /// `root` must point to a managed `Gc<T>` payload allocated in this collector.
    pub unsafe fn remove_root<T: Trace>(&self, root: &T) {
        let payload_addr = std::ptr::from_ref(root) as usize;
        if let Some(header) = self.arena.header_from_payload_addr(payload_addr) {
            self.satb_record_if_active(header);
            let _ = self.global_roots.remove_by_header(header);
        }
    }

    /// Returns true if a young collection cycle is currently in progress.
    #[must_use]
    pub fn is_young_collection(&self) -> bool {
        self.satb_active.load(Ordering::Acquire) != 0
            && self.active_kind.load(Ordering::Acquire) == 0
    }

    /// Returns true if the managed payload at `address` is currently in the young generation.
    #[must_use]
    pub(crate) fn is_young_allocation(&self, address: usize) -> bool {
        let Some(header_addr) = address.checked_sub(HEADER_SIZE) else {
            return false;
        };
        self.arena
            .with_validated_header(header_addr, |validated| {
                // SAFETY: `with_validated_header` validated `header` against active storage
                // (and holds slab/external-LOS locks where applicable).
                let is_young = unsafe { !(&*validated.header()).is_old() };
                Some(is_young)
            })
            .unwrap_or(false)
    }

    /// Marks `owner`'s generational card dirty (remembered set).
    #[inline]
    pub fn remember<T>(&self, owner: &Gc<T>) {
        // SAFETY: `owner` holds a live managed `ObjectHeader`.
        unsafe {
            self.arena.mark_card_for_addr(owner.header_ptr(), 0);
        }
    }

    /// Write barrier for Rust `Gc<T>` facade mutations.
    #[inline]
    pub fn write_barrier<T: Trace>(&self, target: &Gc<T>) {
        self.record_owner_mutation_with_barrier(target.header_ptr(), true);
    }

    /// Cold SATB pre-write barrier helper for JIT-compiled reference stores.
    #[cold]
    #[inline(never)]
    pub fn record_satb_old_ref(&self, old_ref: *mut ObjectHeader) {
        if !old_ref.is_null() {
            self.satb_record_if_active(old_ref);
        }
    }

    /// Cold card-table write-barrier fallback for JIT-compiled reference stores targeting
    /// non-contiguous slab blocks (Windows/Miri) or External LOS objects.
    ///
    /// # Safety
    /// If non-null, `owner` must point to a live managed [`ObjectHeader`] belonging to this collector.
    #[cold]
    #[inline(never)]
    pub unsafe fn mark_slot_card_dirty(&self, owner: *mut ObjectHeader, slot_addr: usize) {
        if !owner.is_null() {
            // SAFETY: caller guarantees `owner` is a live managed object header in this collector.
            unsafe {
                self.arena.mark_card_for_addr(owner, slot_addr);
            }
        }
    }

    /// Returns `(arena_base, arena_end)` for 2-instruction JIT card-table range checks
    /// (`(0, 0)` on non-contiguous slab targets).
    #[inline]
    #[must_use]
    pub const fn arena_address_range(&self) -> (usize, usize) {
        self.arena.address_range()
    }

    /// Returns the biased card-table base pointer for 2-instruction JIT card marks.
    #[inline]
    #[must_use]
    pub fn arena_card_table_bias(&self) -> *mut u8 {
        self.arena.card_table_bias()
    }

    /// Returns the pointer to the 1-byte global SATB active flag for JIT write barriers.
    #[inline]
    #[must_use]
    pub fn satb_active_flag_ptr(&self) -> *const AtomicU8 {
        self.satb_active_ptr()
    }

    /// Returns `true` if any flat slot in this collector currently holds a foreign-collector reference.
    #[inline]
    #[must_use]
    pub fn has_foreign_slots(&self) -> bool {
        self.has_foreign_slots.load(Ordering::Relaxed)
    }

    /// Retains a foreign-collector owner associated with `(owner, byte_offset)`.
    #[cold]
    pub fn set_foreign_slot(
        &self,
        owner: *mut ObjectHeader,
        byte_offset: usize,
        foreign_owner: Arc<dyn std::any::Any + Send + Sync>,
    ) {
        let mut guard = lock(&self.foreign_slots);
        guard.insert((super::ForeignSlotOwner(owner), byte_offset), foreign_owner);
        self.has_foreign_slots.store(true, Ordering::Release);
    }

    /// Releases any foreign-collector owner stored at `(owner, byte_offset)`.
    #[cold]
    pub fn clear_foreign_slot(&self, owner: *mut ObjectHeader, byte_offset: usize) {
        if !self.has_foreign_slots.load(Ordering::Acquire) {
            return;
        }
        let removed = {
            let mut guard = lock(&self.foreign_slots);
            let removed = guard.remove(&(super::ForeignSlotOwner(owner), byte_offset));
            if guard.is_empty() {
                self.has_foreign_slots.store(false, Ordering::Release);
            }
            removed
        };
        drop(removed);
    }

    /// Returns the foreign-collector owner stored at `(owner, byte_offset)`, if any.
    #[cold]
    #[must_use]
    pub fn get_foreign_slot(
        &self,
        owner: *mut ObjectHeader,
        byte_offset: usize,
    ) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        if !self.has_foreign_slots.load(Ordering::Acquire) {
            return None;
        }
        lock(&self.foreign_slots)
            .get(&(super::ForeignSlotOwner(owner), byte_offset))
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collector::{MARK_BARRIERS_OPEN, MARK_BARRIERS_SWEEPING};
    use crate::header::{BIAS_OWNER_MASK, LOCK_MASK, THIN_CONTENDED_BITS, THIN_LOCK_BIT};
    use crate::{Configuration, FlatObjectKind, TypeDescriptor};

    #[test]
    #[expect(clippy::too_many_lines)]
    fn barriers_mirrors_bias_handles_satb_and_sweep_validation_paths() {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .promotion_age(1)
                .diagnostics(true)
                .build(),
        );
        let tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: u32::try_from(HEADER_SIZE + 8).expect("u32"),
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 401,
            klass_owner: None,
        });
        let (h1, s1) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 8, tid, 0, 0)
            .expect("h1");
        let (h2, s2) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 8, tid, 0, 0)
            .expect("h2");
        let (los_hdr, los_slot) = gc
            .alloc_flat_zeroed_rooted(
                24 * 1024,
                crate::header::TYPE_ID_BYTE_ARRAY,
                u32::try_from(24 * 1024 - HEADER_SIZE).expect("u32"),
                0,
            )
            .expect("los");

        // `shade_type_mirror_if_unloadable` with distinct mirror and base_mirror while SATB active.
        gc.types().set_unloadable_mirrors(tid, h1, h2);
        gc.shade_type_mirror_if_unloadable(tid);
        gc.satb_active.store(1, Ordering::Release);
        let prev_mb = gc
            .active_mark_barriers
            .swap(MARK_BARRIERS_OPEN, Ordering::AcqRel);
        let prev_cid = gc.active_cycle_id.swap(1, Ordering::AcqRel);
        let prev_kind = gc.active_kind.swap(1, Ordering::AcqRel);
        gc.shade_type_mirror_if_unloadable(tid);
        gc.write_barrier_off_heap(h1, h2);
        gc.shade_flat_header(h1);
        gc.record_satb_old_ref(std::ptr::null_mut());
        gc.record_satb_old_ref(h1);

        // `satb_record_slow` with cycle_id == 0, old during young, Immix marked, Arena LOS marked.
        gc.active_cycle_id.store(0, Ordering::Release);
        gc.satb_record_slow(h1);
        gc.active_cycle_id.store(1, Ordering::Release);
        gc.active_kind.store(0, Ordering::Release);
        // SAFETY: `h1` and `los_hdr` are live headers.
        unsafe {
            (&*h1).set_old();
            gc.satb_record_slow(h1);
            gc.active_kind.store(1, Ordering::Release);
            let blk = BlockHeader::from_interior_ptr(h2.cast::<u8>());
            (&*blk).try_mark_granule((h2 as usize) & BLOCK_MASK);
            gc.satb_record_slow(h2);
            if !(&*los_hdr).is_external_los() {
                let los_blk = BlockHeader::from_interior_ptr(los_hdr.cast::<u8>());
                (&*los_blk).los_marked_cycle_id.store(1, Ordering::Release);
            }
            gc.satb_record_slow(los_hdr);
        }

        // `record_owner_mutation_with_barrier` (null + active marking with diagnostics) & `mark_owner_card_dirty(null)`.
        gc.mark_owner_card_dirty(std::ptr::null_mut());
        gc.record_owner_mutation_with_barrier(std::ptr::null_mut(), true);
        gc.record_owner_mutation_with_barrier(h1, true);

        // `try_root_live_flat_header` while Marking is open, and while Sweeping (live, dead, stale).
        let (rooted_m, r_slot_m) = gc
            .try_root_live_flat_header(h1 as usize)
            .expect("root during marking");
        gc.unroot_flat_header(r_slot_m, rooted_m);

        let (h3, s3) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 8, tid, 0, 0)
            .expect("h3");
        gc.active_mark_barriers
            .store(MARK_BARRIERS_SWEEPING, Ordering::SeqCst);
        // Mark `h2`'s block as `BLOCK_STATE_FULL` with `sweep_cycle_id = 1` so `h2` (marked) is
        // Live and `h3` (unmarked) is Dead during `try_root_live_flat_header`!
        // SAFETY: `h2` resides inside a valid Immix block.
        let blk2 = unsafe { BlockHeader::from_interior_ptr(h2.cast::<u8>()) };
        // SAFETY: `h3` resides inside a valid Immix block.
        let blk3 = unsafe { BlockHeader::from_interior_ptr(h3.cast::<u8>()) };
        // SAFETY: `blk2` and `blk3` are valid blocks.
        let (prev_st2, prev_st3) = unsafe {
            let s2 = (&*blk2)
                .state
                .swap(crate::arena::BLOCK_STATE_FULL, Ordering::AcqRel);
            let s3 = (&*blk3)
                .state
                .swap(crate::arena::BLOCK_STATE_FULL, Ordering::AcqRel);
            (&*blk2).sweep_cycle_id.store(1, Ordering::Release);
            (&*blk2).tams_cycle_id.store(0, Ordering::Release);
            (&*blk3).sweep_cycle_id.store(1, Ordering::Release);
            (&*blk3).tams_cycle_id.store(0, Ordering::Release);
            (s2, s3)
        };
        let (rooted_s, r_slot_s) = gc
            .try_root_live_flat_header(h2 as usize)
            .expect("live during sweep");
        gc.unroot_flat_header(r_slot_s, rooted_s);
        assert!(gc.try_root_live_flat_header(h3 as usize).is_none());
        // Restore block sweep state & barrier state cleanly.
        // SAFETY: `blk2` and `blk3` are valid blocks.
        unsafe {
            (&*blk2).sweep_cycle_id.store(0, Ordering::Release);
            (&*blk3).sweep_cycle_id.store(0, Ordering::Release);
            (&*blk2).state.store(prev_st2, Ordering::Release);
            (&*blk3).state.store(prev_st3, Ordering::Release);
        }
        gc.unroot_flat_header(s3, h3);
        gc.active_mark_barriers.store(prev_mb, Ordering::SeqCst);
        gc.active_cycle_id.store(prev_cid, Ordering::Release);
        gc.active_kind.store(prev_kind, Ordering::Release);
        gc.satb_active.store(0, Ordering::Release);
        gc.work_pool.clear();

        // `revoke_biased_lock`: unbiased (false), thin-biased (true), contended-biased (true), inflated (false).
        // SAFETY: `h2` is a live header in `gc`.
        unsafe {
            assert!(!gc.revoke_biased_lock(h2));
            let bias_owner = 1u64 << BIAS_OWNER_MASK.trailing_zeros();
            (&*h2)
                .mark_word
                .store(bias_owner | THIN_LOCK_BIT, Ordering::Release);
            assert!(gc.revoke_biased_lock(h2));
            assert_eq!((&*h2).mark_word.load(Ordering::Acquire) & LOCK_MASK, 0);
            (&*h2)
                .mark_word
                .store(bias_owner | THIN_CONTENDED_BITS, Ordering::Release);
            assert!(gc.revoke_biased_lock(h2));
            // LOCK_MASK == 2 (inflated) with bias bits -> returns false.
            (&*h2).mark_word.store(bias_owner | 2, Ordering::Release);
            assert!(!gc.revoke_biased_lock(h2));
            (&*h2).mark_word.store(0, Ordering::Release);
        }

        // `lookup_flat_handle`: 0, Rust Gc handle (rejected), valid flat handle.
        assert!(gc.lookup_flat_handle(0).is_none());
        let rust_obj = Gc::with_collector(&gc, 77u64).into_rooted();
        let rust_handle = rust_obj.as_handle_i64();
        assert!(gc.lookup_flat_handle(rust_handle).is_none());
        // SAFETY: `h2` is live.
        let flat_handle = unsafe { gc.register_flat_handle(h2) };
        let (lh, ls) = gc.lookup_flat_handle(flat_handle).expect("flat handle");
        assert_eq!(lh, h2);
        gc.unroot_flat_header(ls, lh);

        // Null guards & miscellaneous barrier helpers.
        gc.register_handle(ObjectId::from_i64(1), std::ptr::null_mut());
        assert!(!gc.is_live_header_with_id(std::ptr::null_mut(), ObjectId::from_i64(1)));
        let manual_id = gc.add_root(&rust_obj);
        gc.remove_root_by_id(manual_id);
        let manual_id2 = gc.add_root(&rust_obj);
        // SAFETY: `rust_obj` points to a managed payload in `gc`.
        unsafe {
            gc.remove_root(&*rust_obj);
            gc.mark_slot_card_dirty(std::ptr::null_mut(), 0);
            gc.mark_slot_card_dirty(h2, (h2 as usize) + HEADER_SIZE);
        }
        gc.remove_root_by_id(manual_id2);
        assert!(!gc.is_young_collection());
        assert!(!gc.is_young_allocation(0));
        gc.remember(&rust_obj);
        let _ = gc.arena_address_range();
        let _ = gc.arena_card_table_bias();
        let _ = gc.satb_active_flag_ptr();
        gc.clear_foreign_slot(h2, HEADER_SIZE);
        gc.set_foreign_slot(h2, HEADER_SIZE, Arc::new(123u32));
        assert!(gc.get_foreign_slot(h2, HEADER_SIZE).is_some());
        gc.clear_foreign_slot(h2, HEADER_SIZE);
        assert!(!gc.has_foreign_slots());

        gc.unroot_flat_header(los_slot, los_hdr);
        gc.unroot_flat_header(s2, h2);
        gc.unroot_flat_header(s1, h1);
    }
}
