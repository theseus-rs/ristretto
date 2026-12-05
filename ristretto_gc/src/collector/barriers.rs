use super::{GarbageCollector, HandlePtr, MarkWork, Trace, lock};
use crate::arena::{BLOCK_MASK, BlockHeader, DropEntry};
use crate::gc::Gc;
use crate::handles::GlobalRootSlot;
use crate::header::{HeapRef, ObjectHeader};
use crate::identity::ObjectId;
use crate::root_guard::GcRootGuard;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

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

    /// Returns or lazily assigns the stable 48-bit [`ObjectId`] stored inside `header`'s mark word.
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
        let id = ObjectId::from_i64(handle);
        let header = self.lookup_handle(id)?;
        if !self.is_live_header_with_id(header, id) {
            return None;
        }
        // Reject Rust `Gc<T>` allocations (`RUST_KIND_BIT` set) so they can never be
        // type-confused with flat JVM objects or arrays sharing `handle_index`.
        // SAFETY: `is_live_header_with_id` verified `header` belongs to an active block/LOS.
        if unsafe { (&*header).is_rust_gc() } {
            return None;
        }
        self.shade_for_resurrection(header);
        let slot = self.insert_global_root(header);
        Some((header, slot))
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
        if address == 0 || !address.is_multiple_of(align_of::<ObjectHeader>()) {
            return None;
        }
        let header = std::ptr::with_exposed_provenance_mut::<ObjectHeader>(address);
        if !self.arena.is_active_header(header) {
            return None;
        }
        // Shade before rooting so a concurrent SATB mark cannot miss the newly rooted object,
        // then re-verify the header is still active to close any race with concurrent sweeping.
        self.shade_for_resurrection(header);
        let slot = self.insert_global_root(header);
        if !self.arena.is_active_header(header) {
            self.remove_global_root_with_satb(slot, header);
            return None;
        }
        // SAFETY: `header` is rooted and verified to belong to an active block or LOS span.
        let (is_rust_gc, type_id) = unsafe {
            let hdr = &*header;
            (hdr.is_rust_gc(), hdr.type_id)
        };
        if is_rust_gc || type_id == 0 || self.types().get(type_id).is_none() {
            self.remove_global_root_with_satb(slot, header);
            return None;
        }
        Some((header, slot))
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
    }

    /// Resurrection/SATB shade barrier called on `GcWeak::upgrade` and handle recovery.
    #[inline]
    pub(crate) fn shade_for_resurrection(&self, header: *mut ObjectHeader) {
        self.satb_record_if_active(header);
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
            self.diagnostics
                .pending_barrier_records
                .fetch_add(1, Ordering::Relaxed);
            if self.config.diagnostics {
                self.diagnostics
                    .barrier_record
                    .record(crate::diagnostics::now());
            }
            // Re-push mutated parent to mark queue so any unrooted child edge is traced.
            lock(&self.mark_queue).push(MarkWork::plain(owner));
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

    pub(crate) fn lookup_handle(&self, id: ObjectId) -> Option<*mut ObjectHeader> {
        self.handle_index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .map(|h| h.0)
    }

    /// Verifies safely (without dereferencing reclaimed memory) that `header` is a currently
    /// live allocation inside this collector matching `expected_id`.
    #[must_use]
    pub(crate) fn is_live_header_with_id(
        &self,
        header: *mut ObjectHeader,
        expected_id: ObjectId,
    ) -> bool {
        if !self.arena.is_active_header(header) {
            return false;
        }
        // SAFETY: `is_active_header` verified `header` belongs to an active block or LOS span.
        let existing = unsafe { (&*header).existing_id() };
        let expected = expected_id.to_i64().cast_unsigned();
        existing.is_none_or(|id| id == expected)
    }

    /// Registers `root` as a manual global root and returns its removal token ID.
    ///
    /// # Panics
    /// Panics if `root` belongs to a different collector or points to an expired/reclaimed edge.
    pub fn add_root<T: Trace>(&self, root: &Gc<T>) -> usize {
        assert!(
            root.belongs_to(self),
            "cannot register root from a foreign collector"
        );
        assert!(
            self.is_live_header_with_id(root.header_ptr(), root.identity()),
            "cannot register an expired heap edge as a root"
        );
        self.insert_global_root(root.header_ptr()).as_usize()
    }

    /// Wraps `root` in a new [`GcRootGuard<T>`].
    ///
    /// # Panics
    /// Panics if `root` belongs to a different collector or points to an expired/reclaimed edge.
    pub fn create_root_guard<T: Trace>(self: &Arc<Self>, root: Gc<T>) -> GcRootGuard<T> {
        assert!(
            root.belongs_to(self),
            "cannot create root guard for a handle from a foreign collector"
        );
        assert!(
            self.is_live_header_with_id(root.header_ptr(), root.identity()),
            "cannot create root guard for an expired heap edge"
        );
        let slot = self.insert_global_root(root.header_ptr());
        GcRootGuard::new(self.clone(), slot, root)
    }

    /// Removes a manual global root previously registered via [`Self::add_root`].
    pub fn remove_root_by_id(&self, id: usize) {
        if let Some(header) = self.global_roots.remove(GlobalRootSlot::from_usize(id)) {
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
    pub fn is_young_allocation(&self, address: usize) -> bool {
        self.arena
            .header_from_payload_addr(address)
            .is_some_and(|hdr| {
                // SAFETY: `header_from_payload_addr` validated `hdr` against active arena storage.
                unsafe { !(&*hdr).is_old() }
            })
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
        guard.insert((owner as usize, byte_offset), foreign_owner);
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
            let removed = guard.remove(&(owner as usize, byte_offset));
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
            .get(&(owner as usize, byte_offset))
            .cloned()
    }
}
