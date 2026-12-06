use super::{CollectionKind, GarbageCollector, Trace, lock};
use crate::arena::{BLOCK_MASK, BLOCK_SIZE, BlockHeader, DropEntry, MAX_IMMIX_OBJECT_SIZE};
use crate::error::{Error, Result};
use crate::finalizer::FinalizerFn;
use crate::gc::Gc;
use crate::handles::GlobalRootSlot;
use crate::handshake::MutatorSlot;
use crate::header::{
    EXTERNAL_LOS_BIT, FlatObjectKind, HAS_DROP_BIT, HASH_BIT, HEADER_SIZE, HeapRef, ID_HASH_SHIFT,
    IS_REFERENCE_BIT, LOS_BIT, ObjectHeader, RUST_KIND_BIT, align_granule, rust_type_id,
};
use crate::identity::ObjectId;
use crate::root_guard::GcRootGuard;
use crate::tlab::{Tlab, current_thread_slot, try_with_current_tlab, with_current_tlab};
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl GarbageCollector {
    /// Allocates a flat zeroed JVM object or array using the current thread's attached TLAB
    /// (falling back to the collector's fallback TLAB if no context is attached).
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if the heap budget or arena cannot satisfy the allocation.
    #[inline]
    pub fn alloc_flat_zeroed(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<HeapRef> {
        if let Some(result) = with_current_tlab(self, |tlab, slot| {
            tlab.alloc_flat_zeroed(self, slot, total_size, type_id, aux, extra_flags)
        }) {
            return result;
        }
        let mut fallback = lock(&self.fallback);
        let fb = fallback.as_mut().ok_or(Error::OutOfMemory)?;
        fb.tlab
            .alloc_flat_zeroed(self, &fb.slot, total_size, type_id, aux, extra_flags)
    }

    /// Allocates a flat zero-initialized JVM object or array and returns its header pointer
    /// together with an owning [`GlobalRootSlot`].
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage is exhausted.
    pub fn alloc_flat_zeroed_rooted(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        self.alloc_flat_raw(total_size, type_id, aux, extra_flags, true, true)
    }

    /// Asynchronously allocates a flat zero-initialized JVM object or array, awaiting
    /// collection recovery instead of running synchronous recovery cycles inline.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage remains exhausted.
    pub async fn alloc_flat_zeroed_rooted_async(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        match self.alloc_flat_raw(aligned, type_id, aux, extra_flags, false, true) {
            Ok(pair) => return Ok(pair),
            Err(Error::OutOfMemory) => {}
            Err(err) => return Err(err),
        }
        self.make_room_async(aligned).await?;
        self.alloc_flat_raw(aligned, type_id, aux, extra_flags, false, true)
    }

    /// Ultra-fast synchronous TLAB bump allocation for the interpreter/JIT hot path.
    /// Never triggers TLAB refill, safepoints, or blocking recovery; returns `None` on
    /// slow path (TLAB full, budget hit, or LOS > 16 KiB).
    #[inline]
    pub fn try_alloc_flat_fast_unrooted(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Option<HeapRef> {
        if (extra_flags & IS_REFERENCE_BIT) != 0 {
            return None;
        }
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        if aligned > MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        if self.try_reserve_managed_bytes_once(aligned).is_err() {
            return None;
        }
        let alloc = try_with_current_tlab(self, |tlab, slot| {
            if slot.safepoint_flag.load(Ordering::Relaxed) != 0 {
                return None;
            }
            let raw = tlab.alloc_fast_uncounted(aligned)?;
            // SAFETY: `raw` is a fresh 16-byte-aligned region of `aligned` bytes inside `tlab.block`.
            unsafe {
                if aligned > HEADER_SIZE {
                    std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, aligned - HEADER_SIZE);
                }
                let header = raw.cast::<ObjectHeader>();
                (*header).init(tlab.alloc_mark_word | extra_flags, type_id, aux);
                if !tlab.block.is_null() {
                    let blk = &*tlab.block;
                    let offset = (raw as usize) & BLOCK_MASK;
                    blk.set_object_start(offset);
                    blk.charged_bytes.fetch_add(aligned, Ordering::Relaxed);
                    blk.object_count.fetch_add(1, Ordering::Relaxed);
                }
                self.live_objects.fetch_add(1, Ordering::Relaxed);
                Some(HeapRef(header))
            }
        })
        .flatten();
        if alloc.is_none() {
            self.release_managed_bytes(aligned);
        }
        alloc
    }

    /// Asynchronously clones a flat JVM object or array directly into Immix storage,
    /// preserving exact payload contents while issuing a fresh unlocked header.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage is exhausted.
    ///
    /// # Safety
    /// `src` must point to a valid, rooted flat JVM `ObjectHeader` belonging to this collector.
    pub async unsafe fn alloc_flat_clone_rooted_async(
        &self,
        src: HeapRef,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        // SAFETY: caller guarantees `src` is a live rooted flat JVM header.
        let (type_id, aux, is_ref, total_size, has_refs) = unsafe {
            let hdr = &*src.0;
            let desc = self.types.get(hdr.type_id).ok_or(Error::OutOfMemory)?;
            let total = desc.total_alloc_size(hdr.aux);
            let refs = match desc.kind {
                FlatObjectKind::Instance => !desc.ref_offsets.is_empty(),
                FlatObjectKind::ReferenceArray => hdr.aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (hdr.type_id, hdr.aux, hdr.is_reference_object(), total, refs)
        };
        let extra_flags = if is_ref { IS_REFERENCE_BIT } else { 0 };
        let (dst, slot) = self
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, extra_flags)
            .await?;
        let payload_len = total_size.saturating_sub(HEADER_SIZE);
        if payload_len > 0 {
            // SAFETY: both `src` and `dst` are rooted live flat allocations of `total_size` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    ObjectHeader::payload_ptr(src.0),
                    ObjectHeader::payload_ptr(dst),
                    payload_len,
                );
            }
        }
        if has_refs && payload_len > 0 {
            // SAFETY: `dst` is a rooted live flat allocation of `total_size` bytes.
            unsafe {
                self.arena
                    .mark_card_range_for_addr(dst, HEADER_SIZE, total_size);
            }
        }
        if has_refs && self.satb_active.load(Ordering::Acquire) != 0 {
            self.enqueue_mark_root(dst);
        }
        Ok((dst, slot))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "atomic flat JVM allocation and publication across TLAB and LOS paths"
    )]
    fn alloc_flat_raw(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
        allow_recovery: bool,
        register_root: bool,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        if allow_recovery {
            self.reserve_managed_bytes(aligned)?;
        } else {
            self.try_reserve_managed_bytes_once(aligned)?;
        }

        let publish_flat =
            |header: *mut ObjectHeader, is_los: bool, is_ext: bool, already_zeroed: bool| {
                let los_flag = if is_los { LOS_BIT } else { 0 };
                let ext_flag = if is_ext { EXTERNAL_LOS_BIT } else { 0 };
                let mark_word = self.current_alloc_mark_word() | extra_flags | los_flag | ext_flag;
                // SAFETY: `header` is a freshly allocated `aligned`-byte region.
                unsafe {
                    if !already_zeroed && aligned > HEADER_SIZE {
                        std::ptr::write_bytes(
                            header.cast::<u8>().add(HEADER_SIZE),
                            0,
                            aligned - HEADER_SIZE,
                        );
                    }
                    (*header).init(mark_word, type_id, aux);
                }
                if !is_los {
                    // SAFETY: non-LOS object sits inside a 64 KiB-aligned Immix block.
                    let blk = unsafe { &*BlockHeader::from_interior_ptr(header.cast::<u8>()) };
                    let offset = (header as usize) & BLOCK_MASK;
                    blk.set_object_start(offset);
                    blk.charged_bytes.fetch_add(aligned, Ordering::Relaxed);
                    blk.object_count.fetch_add(1, Ordering::Relaxed);
                }
                if (extra_flags & IS_REFERENCE_BIT) != 0 {
                    self.register_flat_reference(header);
                }
                let root_slot = if register_root {
                    self.insert_global_root(header)
                } else {
                    GlobalRootSlot::from_usize(0)
                };
                self.live_objects.fetch_add(1, Ordering::Relaxed);
                (header, root_slot)
            };

        if aligned <= MAX_IMMIX_OBJECT_SIZE {
            let run_tlab = |tlab: &mut Tlab,
                            slot: &MutatorSlot,
                            attach_for_publish: bool|
             -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
                if tlab.remaining_bytes() < aligned {
                    if allow_recovery {
                        tlab.refill(self, slot, aligned, false)?;
                    } else {
                        tlab.retire_block(self, slot);
                        let blk = self
                            .arena
                            .acquire_empty_block(self.current_tams_cycle_id())?;
                        tlab.block = blk;
                        tlab.recycling = false;
                        tlab.cursor = BlockHeader::payload_start(blk);
                        tlab.limit = BlockHeader::payload_end(blk);
                        slot.active_tlab_block.store(blk, Ordering::Release);
                    }
                }
                let _publish_attach = attach_for_publish.then(|| {
                    let prev = slot.attach();
                    DetachSlot(slot, prev)
                });
                let raw = tlab
                    .alloc_fast_uncounted(aligned)
                    .ok_or(Error::OutOfMemory)?;
                Ok(publish_flat(
                    raw.cast::<ObjectHeader>(),
                    false,
                    false,
                    false,
                ))
            };

            let res = if let Some(res) =
                with_current_tlab(self, |tlab, slot| run_tlab(tlab, slot, false))
            {
                res
            } else {
                let mut fallback = lock(&self.fallback);
                match fallback.as_mut() {
                    Some(fb) => run_tlab(&mut fb.tlab, &fb.slot, true),
                    None => Err(Error::OutOfMemory),
                }
            };
            match res {
                Ok(pair) => Ok(pair),
                Err(err) => {
                    self.release_managed_bytes(aligned);
                    Err(err)
                }
            }
        } else {
            let fallback_attach = if current_thread_slot().is_none() {
                let slot = lock(&self.fallback).as_ref().map(|fb| fb.slot.clone());
                slot.map(|s| {
                    let prev = s.attach();
                    (s, prev)
                })
            } else {
                None
            };
            let _detach_guard = DetachFallback(fallback_attach);
            let born_cycle = self.current_cycle_id();
            let tams_cycle = self.current_tams_cycle_id();
            let (header, is_ext, already_zeroed) = match self.arena.allocate_large(
                aligned,
                HEADER_SIZE,
                aligned,
                born_cycle,
                tams_cycle,
            ) {
                Ok(triple) => triple,
                Err(err) => {
                    self.release_managed_bytes(aligned);
                    return Err(err);
                }
            };
            Ok(publish_flat(header, true, is_ext, already_zeroed))
        }
    }

    pub(crate) fn allocate_rust_guard<T: Trace + 'static>(
        self: &Arc<Self>,
        data: T,
        finalize_fn: Option<FinalizerFn>,
        allow_recovery: bool,
    ) -> Result<GcRootGuard<T>> {
        let (header, slot) = self
            .allocate_rust_raw(data, finalize_fn, allow_recovery, true)
            .map_err(|(err, _)| err)?;
        let edge = Gc::from_header_edge(Arc::downgrade(self), header);
        Ok(GcRootGuard::new(self.clone(), slot, edge))
    }

    pub(crate) fn allocate_rust_guard_once<T: Trace + 'static>(
        self: &Arc<Self>,
        data: T,
        finalize_fn: Option<FinalizerFn>,
    ) -> std::result::Result<GcRootGuard<T>, (Error, T)> {
        let (header, slot) = self.allocate_rust_raw(data, finalize_fn, false, true)?;
        let edge = Gc::from_header_edge(Arc::downgrade(self), header);
        Ok(GcRootGuard::new(self.clone(), slot, edge))
    }

    pub(crate) fn allocate_rust_unrooted<T: Trace + 'static>(
        &self,
        data: T,
        finalize_fn: Option<FinalizerFn>,
        allow_recovery: bool,
    ) -> Result<Gc<T>> {
        let (header, _) = self
            .allocate_rust_raw(data, finalize_fn, allow_recovery, false)
            .map_err(|(err, _)| err)?;
        Ok(Gc::from_header_edge(self.weak_self(), header))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "atomic publication of Immix/LOS header, payload, drop list, and root slot"
    )]
    fn allocate_rust_raw<T: Trace + 'static>(
        &self,
        data: T,
        finalize_fn: Option<FinalizerFn>,
        allow_recovery: bool,
        register_root: bool,
    ) -> std::result::Result<(*mut ObjectHeader, GlobalRootSlot), (Error, T)> {
        let type_id = rust_type_id::<T>(finalize_fn);
        let payload_size = size_of::<T>().max(1);
        let align = align_of::<T>().max(HEADER_SIZE);
        let total_size = align_granule(HEADER_SIZE.saturating_add(payload_size));
        let external = data.external_size();
        let Some(charged) = size_of::<T>().checked_add(external) else {
            return Err((Error::OutOfMemory, data));
        };

        let reserve_res = if allow_recovery {
            self.reserve_managed_bytes(charged)
        } else {
            self.try_reserve_managed_bytes_once(charged)
        };
        if let Err(err) = reserve_res {
            return Err((err, data));
        }

        let has_heap_owner = data.heap_owner().is_some();
        let needs_drop = std::mem::needs_drop::<T>() || finalize_fn.is_some() || has_heap_owner;
        let drop_flag = if needs_drop { HAS_DROP_BIT } else { 0 };
        let aux = u32::try_from(charged).unwrap_or(0);

        // Assign a unique 48-bit ObjectId eagerly on Rust Gc<T> allocations (1 thread-local add)
        // so stale-edge checks and post-reclamation `Gc::identity()` never dereference dead memory.
        let raw_id =
            ObjectId::allocate().map_or(1, |id| id.to_i64().cast_unsigned()) & ((1u64 << 48) - 1);
        let raw_id = if raw_id == 0 { 1 } else { raw_id };
        let base_flags = RUST_KIND_BIT | drop_flag | HASH_BIT | (raw_id << ID_HASH_SHIFT);

        let publish_in_place = |header: *mut ObjectHeader,
                                is_los: bool,
                                is_ext: bool,
                                mut value: T|
         -> (*mut ObjectHeader, GlobalRootSlot) {
            let los_flag = if is_los { LOS_BIT } else { 0 };
            let ext_flag = if is_ext { EXTERNAL_LOS_BIT } else { 0 };
            let mark_word = self.current_alloc_mark_word() | base_flags | los_flag | ext_flag;
            // SAFETY: `header` is a freshly allocated, properly aligned region of `total_size`.
            unsafe {
                (*header).init(mark_word, type_id, aux);
            }

            let payload_ptr = ObjectHeader::payload_ptr(header);
            let weak_gc = self.weak_self();
            // SAFETY: `value` is exclusively owned right here before publication into `header`.
            let owner_ctx =
                unsafe { crate::TraceOwner::new_unchecked(&weak_gc, payload_ptr as usize) };
            // SAFETY: `header` is freshly allocated and `value` is being attached to it.
            unsafe {
                value.attach(owner_ctx);
            }

            // Write `T` directly into the inline payload immediately after the 16-byte header.
            // SAFETY: `payload_ptr` is aligned to `align` and has room for `size_of::<T>()`.
            unsafe {
                std::ptr::write(payload_ptr.cast::<T>(), value);
            }

            // Register `obj_start_bitmap` bit & drop entry BEFORE releasing TLAB lock!
            if !is_los {
                // SAFETY: non-LOS object sits inside a 64 KiB-aligned Immix block.
                let block = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
                let offset = (header as usize) & BLOCK_MASK;
                // SAFETY: `block` is exclusively held in `BLOCK_STATE_ALLOCATING` by TLAB lock.
                let blk = unsafe { &*block };
                blk.set_object_start(offset);
                if needs_drop {
                    blk.register_drop_entry(DropEntry {
                        header,
                        charged_bytes: charged,
                    });
                }
            }

            let root_slot = if register_root {
                self.insert_global_root(header)
            } else {
                GlobalRootSlot::from_usize(0)
            };
            // Objects allocated during active marking live in G1-TAMS-protected blocks/LOS;
            // if they carry Rust GC children, enqueue them so children in sweep_blocks are traced!
            if T::may_contain_gc_references()
                && let Some(_barrier) = self.begin_mark_barrier()
            {
                self.enqueue_mark_root(header);
            }
            self.live_objects.fetch_add(1, Ordering::Relaxed);
            (header, root_slot)
        };

        if total_size <= MAX_IMMIX_OBJECT_SIZE && align <= HEADER_SIZE {
            // Hold the TLAB lock across allocation AND full publication (header, payload,
            // obj_start_bitmap, DropEntry, GlobalRoot) so neither another thread nor
            // `retire_idle_and_self_tlabs()` can retire/sweep this block mid-construction!
            let mut value_opt = Some(data);
            let mut run_tlab = |tlab: &mut Tlab,
                                slot: &MutatorSlot,
                                attach_for_publish: bool|
             -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
                // Refill BEFORE attaching fallback slot so refill's recovery/assist never
                // holds `fallback.slot` attached while competing for `step_lock`.
                if tlab.remaining_bytes() < total_size {
                    if allow_recovery {
                        tlab.refill(self, slot, total_size, false)?;
                    } else {
                        tlab.retire_block(self, slot);
                        let blk = self
                            .arena
                            .acquire_empty_block(self.current_tams_cycle_id())?;
                        tlab.block = blk;
                        tlab.recycling = false;
                        tlab.cursor = BlockHeader::payload_start(blk);
                        tlab.limit = BlockHeader::payload_end(blk);
                        slot.active_tlab_block.store(blk, Ordering::Release);
                    }
                }
                let _publish_attach = attach_for_publish.then(|| {
                    let prev = slot.attach();
                    DetachSlot(slot, prev)
                });
                let raw = tlab
                    .alloc_fast_uncounted(total_size)
                    .ok_or(Error::OutOfMemory)?;
                let header = raw.cast::<ObjectHeader>();
                let Some(val) = value_opt.take() else {
                    return Err(Error::OutOfMemory);
                };
                let result = publish_in_place(header, false, false, val);
                if !tlab.block.is_null() {
                    // SAFETY: `tlab.block` is exclusively held by this TLAB lock.
                    let blk = unsafe { &*tlab.block };
                    blk.charged_bytes.fetch_add(charged, Ordering::Relaxed);
                    blk.object_count.fetch_add(1, Ordering::Relaxed);
                }
                Ok(result)
            };

            let alloc_res = if let Some(res) =
                with_current_tlab(self, |tlab, slot| run_tlab(tlab, slot, false))
            {
                res
            } else {
                let mut fallback = lock(&self.fallback);
                match fallback.as_mut() {
                    Some(fb) => run_tlab(&mut fb.tlab, &fb.slot, true),
                    None => Err(Error::OutOfMemory),
                }
            };

            match alloc_res {
                Ok(pair) => Ok(pair),
                Err(err) => {
                    self.release_managed_bytes(charged);
                    if let Some(val) = value_opt {
                        Err((err, val))
                    } else {
                        // `value_opt` is only taken after allocation succeeds above.
                        Ok((std::ptr::null_mut(), GlobalRootSlot::from_usize(0)))
                    }
                }
            }
        } else {
            // Attach while allocating & publishing LOS so no concurrent RootScan/Remark
            // handshake can complete between `allocate_large` and `insert_global_root`!
            let fallback_attach = if current_thread_slot().is_none() {
                let slot = lock(&self.fallback).as_ref().map(|fb| fb.slot.clone());
                slot.map(|s| {
                    let prev = s.attach();
                    (s, prev)
                })
            } else {
                None
            };
            let _detach_guard = DetachFallback(fallback_attach);
            // Large Object Space path (`born_cycle_id` read while attached so G1-TAMS protects it).
            let born_cycle = self.current_cycle_id();
            let tams_cycle = self.current_tams_cycle_id();
            let (header, is_ext, _) = match self
                .arena
                .allocate_large(total_size, align, charged, born_cycle, tams_cycle)
            {
                Ok(triple) => triple,
                Err(err) => {
                    self.release_managed_bytes(charged);
                    return Err((err, data));
                }
            };
            Ok(publish_in_place(header, true, is_ext, data))
        }
    }

    /// Current live managed byte charge.
    #[inline]
    #[must_use]
    pub fn managed_bytes(&self) -> usize {
        self.managed_bytes.load(Ordering::Relaxed)
    }

    pub(crate) fn record_object_allocated(&self, count: usize) {
        self.live_objects.fetch_add(count, Ordering::Relaxed);
    }

    pub(crate) fn record_tlab_managed_bytes(&self, bytes: usize) {
        let new_live = self
            .managed_bytes
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        self.peak_heap_bytes.fetch_max(new_live, Ordering::Relaxed);
        self.account_tlab_bytes(bytes);
    }

    pub(crate) fn account_tlab_bytes(&self, bytes: usize) {
        let debt = self
            .allocation_debt
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        self.cumulative_allocated
            .fetch_add(bytes as u64, Ordering::Relaxed);
        self.check_pacing_trigger(debt);
    }

    pub(crate) fn try_reserve_managed_bytes_once(&self, size: usize) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            let new_live = self
                .managed_bytes
                .fetch_add(size, Ordering::Relaxed)
                .saturating_add(size);
            self.peak_heap_bytes.fetch_max(new_live, Ordering::Relaxed);
            self.account_tlab_bytes(size);
            return Ok(());
        }
        let mut cur = self.managed_bytes.load(Ordering::Relaxed);
        loop {
            let Some(next) = cur.checked_add(size) else {
                return Err(Error::OutOfMemory);
            };
            if next > limit {
                return Err(Error::OutOfMemory);
            }
            match self.managed_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    self.peak_heap_bytes.fetch_max(next, Ordering::Relaxed);
                    self.account_tlab_bytes(size);
                    return Ok(());
                }
                Err(observed) => cur = observed,
            }
        }
    }

    pub(crate) fn reserve_managed_bytes(&self, size: usize) -> Result<()> {
        if self.try_reserve_managed_bytes_once(size).is_ok() {
            return Ok(());
        }
        // Budget reached: perform recovery collection (bounded young then full) and retry.
        self.make_room(size)?;
        self.try_reserve_managed_bytes_once(size)
    }

    pub(crate) fn release_managed_bytes(&self, size: usize) {
        let _ = self
            .managed_bytes
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(size))
            });
    }

    /// Prepares headroom before a TLAB refill, triggering concurrent GC, performing
    /// bounded mutator assist, or recovering headroom when heap occupancy approaches `max_heap_bytes`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `min_bytes` exceeds `max_heap_bytes` even after collection.
    pub(crate) fn prepare_tlab_refill(&self, min_bytes: usize, check_budget: bool) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            return Ok(());
        }
        let has_cell_guards = crate::cell::has_guards();
        let live = self.managed_bytes.load(Ordering::Relaxed);
        if check_budget && !has_cell_guards && live.saturating_add(min_bytes) > limit {
            self.make_room(min_bytes)?;
            return Ok(());
        }
        // Trigger background cycle proactively at 55% occupancy (only locking if idle).
        let trigger = (limit * 55) / 100;
        if live.saturating_add(min_bytes) > trigger {
            if !self.cycle_active.load(Ordering::Relaxed) {
                self.request_collection(CollectionKind::Young);
            }
            // If headroom is critically low (< 10%), perform a bounded assist step right here
            // instead of risking OOM under a burst of allocations, unless a managed cell guard
            // is held on this thread (to preserve lock ordering with `RwLock::trace`).
            if !has_cell_guards && live.saturating_add(min_bytes) > (limit * 9) / 10 {
                #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
                let _stall = self.pause_recorder().map(|recorder| {
                    recorder.record_stall(crate::pause_recorder::StallKind::AllocationAssist)
                });
                let _ = self.step();
            }
        }
        Ok(())
    }

    pub(crate) fn acquire_empty_block_with_recovery(&self) -> Result<*mut BlockHeader> {
        let tams = self.current_tams_cycle_id();
        if let Ok(blk) = self.arena.acquire_empty_block(tams) {
            return Ok(blk);
        }
        if crate::cell::has_guards() {
            self.request_collection(CollectionKind::Full);
            return self.arena.acquire_empty_block(self.current_tams_cycle_id());
        }
        // Arena out of free blocks -> run a full collection and retry once.
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        let _stall = self.pause_recorder().map(|recorder| {
            recorder.record_stall(crate::pause_recorder::StallKind::MakeRoomRecovery)
        });
        self.collect_full()?;
        self.arena.acquire_empty_block(self.current_tams_cycle_id())
    }

    fn check_pacing_trigger(&self, debt: usize) {
        if self.config.allocation_threshold == usize::MAX {
            return;
        }
        let limit = self.config.max_heap_bytes;
        let threshold = if limit == usize::MAX {
            if self.config.initial_heap_bytes > 0
                && self.config.allocation_threshold
                    == crate::config::DEFAULT_ALLOCATION_THRESHOLD_BYTES
            {
                self.config.initial_heap_bytes.max(256 * 1024)
            } else {
                self.config.allocation_threshold
            }
        } else if self.config.allocation_threshold
            == crate::config::DEFAULT_ALLOCATION_THRESHOLD_BYTES
        {
            if self.config.initial_heap_bytes > 0 {
                self.config
                    .initial_heap_bytes
                    .min((limit / 2).max(256 * 1024))
                    .max(256 * 1024)
            } else {
                // Scale default young pacing trigger to ~45% of bounded heap (up to 32 MiB) so
                // 64 MiB+ heaps avoid 1,000+ GCs/sec churn while leaving >50% concurrent headroom.
                ((limit * 45) / 100).clamp(256 * 1024, 32 * 1024 * 1024)
            }
        } else {
            self.config
                .allocation_threshold
                .min((limit / 2).max(256 * 1024))
        };
        if debt >= threshold {
            self.allocation_debt.store(0, Ordering::Relaxed);
            if !self.cycle_active.load(Ordering::Relaxed) {
                self.request_collection(CollectionKind::Young);
            }
        } else if limit != usize::MAX
            && !self.cycle_active.load(Ordering::Relaxed)
            && (self.managed_bytes.load(Ordering::Relaxed) >= (limit * 55) / 100
                || (limit >= BLOCK_SIZE * 4
                    && self.arena.committed_blocks().saturating_mul(BLOCK_SIZE)
                        >= (limit * 45) / 100))
        {
            self.allocation_debt.store(0, Ordering::Relaxed);
            self.request_collection(CollectionKind::Young);
        }
    }

    /// Ensures `size` bytes of managed headroom are available, triggering collection if needed.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `size` cannot fit even after full collection.
    pub fn make_room(&self, size: usize) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            return Ok(());
        }
        if size > limit {
            return Err(Error::OutOfMemory);
        }
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        let _measure = self
            .diagnostics
            .allocation_recovery
            .measure(self.config.diagnostics);
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        let _stall = self.pause_recorder().map(|recorder| {
            recorder.record_stall(crate::pause_recorder::StallKind::MakeRoomRecovery)
        });
        // Try young collection first if we haven't already; then full collection.
        self.run_collection_to_completion(CollectionKind::Young)?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        self.collect_full()?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        // One more full pass in case finalizers/weak references freed additional graphs.
        self.collect_full()?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            Ok(())
        } else {
            Err(Error::OutOfMemory)
        }
    }

    /// Asynchronously ensures `size` bytes of managed headroom are available.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `size` cannot fit even after full collection.
    pub async fn make_room_async(&self, size: usize) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX
            || self
                .managed_bytes
                .load(Ordering::Relaxed)
                .saturating_add(size)
                <= limit
        {
            return Ok(());
        }
        if size > limit {
            return Err(Error::OutOfMemory);
        }
        let _measure = self
            .diagnostics
            .async_allocation_recovery
            .measure(self.config.diagnostics);
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        let _stall = self.pause_recorder().map(|recorder| {
            recorder.record_stall(crate::pause_recorder::StallKind::MakeRoomRecovery)
        });
        self.collect_full_async().await?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        self.collect_full_async().await?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            Ok(())
        } else {
            Err(Error::OutOfMemory)
        }
    }

    /// Records external allocation bytes against the pacing trigger.
    pub fn record_allocation(&self, size: usize) {
        self.account_tlab_bytes(size);
    }
}

struct DetachFallback(Option<(Arc<MutatorSlot>, crate::handshake::AttachToken)>);

impl Drop for DetachFallback {
    fn drop(&mut self) {
        if let Some((slot, prev)) = &self.0 {
            slot.detach(*prev);
        }
    }
}

struct DetachSlot<'a>(&'a MutatorSlot, crate::handshake::AttachToken);

impl Drop for DetachSlot<'_> {
    fn drop(&mut self) {
        self.0.detach(self.1);
    }
}
