use super::{CollectionKind, GarbageCollector, Trace, lock};
use crate::arena::{
    BLOCK_MASK, BLOCK_SIZE, BLOCK_STATE_FULL, BlockHeader, DropEntry, FIRST_USABLE_LINE, GEN_OLD,
    GEN_YOUNG, LINE_SIZE, LargeAllocation, MAX_IMMIX_OBJECT_SIZE,
};
use crate::error::{Error, Result};
use crate::finalizer::FinalizerFn;
use crate::gc::Gc;
use crate::handles::GlobalRootSlot;
use crate::handshake::MutatorSlot;
use crate::header::{
    FlatObjectKind, HAS_DROP_BIT, HASH_BIT, HEADER_SIZE, HeapRef, ID_HASH_SHIFT,
    ID_HASH_VALUE_MASK, IS_REFERENCE_BIT, OLD_BIT, ObjectHeader, RUST_KIND_BIT, align_granule,
    rust_type_id,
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
        let Some(fb) = fallback.as_mut() else {
            return Err(Error::OutOfMemory);
        };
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
        if self.config.max_heap_bytes == usize::MAX {
            // Unbounded heap hit an OS/arena allocation failure: clear all softly-reachable
            // references before retrying or throwing `OutOfMemoryError`.
            self.retire_idle_and_self_tlabs();
            self.collect_full_async().await?;
            self.collect_full_async().await?;
        } else {
            self.make_room_async(aligned).await?;
        }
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
        } else if self.satb_active.load(Ordering::Relaxed) != 0
            && self.active_kind.load(Ordering::Relaxed) != 0
        {
            self.shade_type_mirror_if_unloadable(type_id);
        }
        alloc
    }

    /// Copies `aligned_payload_len` bytes of an `Instance` payload from `src_bytes` to `dst_bytes`,
    /// preserving pointer provenance via `AtomicPtr` for reference fields and using atomic word
    /// loads/stores for non-reference fields.
    ///
    /// # Safety
    /// Both `src_bytes` and `dst_bytes` must point to 8-byte-aligned payloads of live instances
    /// described by `desc`, with at least `aligned_payload_len` bytes (a multiple of 8).
    #[cfg(target_pointer_width = "64")]
    unsafe fn copy_instance_payload_atomic(
        src_bytes: *const u8,
        dst_bytes: *mut u8,
        desc: &crate::header::TypeDescriptor,
        aligned_payload_len: usize,
    ) {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::{AtomicPtr, Ordering};

        let ref_size = size_of::<*mut ObjectHeader>();
        let is_ref_slot = |abs_off: usize| -> bool {
            desc.ref_offsets.iter().any(|&ro| {
                let r = ro as usize;
                abs_off < r + ref_size && r < abs_off + ref_size
            })
        };
        let mut rel = 0usize;
        while rel + 8 <= aligned_payload_len {
            let abs_off = HEADER_SIZE + rel;
            if is_ref_slot(abs_off) {
                // SAFETY: reference fields are pointer-aligned inside both live instances.
                unsafe {
                    let val = (*src_bytes.add(rel).cast::<AtomicPtr<ObjectHeader>>())
                        .load(Ordering::Relaxed);
                    (*dst_bytes.add(rel).cast::<AtomicPtr<ObjectHeader>>())
                        .store(val, Ordering::Relaxed);
                }
            } else {
                // SAFETY: 8-byte aligned non-reference slice inside both live instances.
                unsafe {
                    let val = (*src_bytes.add(rel).cast::<AtomicU64>()).load(Ordering::Relaxed);
                    (*dst_bytes.add(rel).cast::<AtomicU64>()).store(val, Ordering::Relaxed);
                }
            }
            rel += 8;
        }
    }

    /// 32-bit target implementation of [`Self::copy_instance_payload_atomic`] (e.g. `wasm32`),
    /// where reference slots are 4-byte aligned while `long`/`double` slots are 8-byte aligned.
    ///
    /// # Safety
    /// Both `src_bytes` and `dst_bytes` must point to 8-byte-aligned payloads of live instances
    /// described by `desc`, with at least `aligned_payload_len` bytes (a multiple of 8).
    #[cfg(not(target_pointer_width = "64"))]
    unsafe fn copy_instance_payload_atomic(
        src_bytes: *const u8,
        dst_bytes: *mut u8,
        desc: &crate::header::TypeDescriptor,
        aligned_payload_len: usize,
    ) {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

        let ref_size = size_of::<*mut ObjectHeader>();
        let is_ref_slot = |abs_off: usize| -> bool {
            desc.ref_offsets.iter().any(|&ro| {
                let r = ro as usize;
                abs_off < r + ref_size && r < abs_off + ref_size
            })
        };
        let mut rel = 0usize;
        while rel + 8 <= aligned_payload_len {
            let abs0 = HEADER_SIZE + rel;
            let abs1 = abs0 + 4;
            let r0 = is_ref_slot(abs0);
            let r1 = is_ref_slot(abs1);
            if !r0 && !r1 {
                // SAFETY: 8-byte aligned non-reference chunk inside both live instances.
                unsafe {
                    let val = (*src_bytes.add(rel).cast::<AtomicU64>()).load(Ordering::Relaxed);
                    (*dst_bytes.add(rel).cast::<AtomicU64>()).store(val, Ordering::Relaxed);
                }
            } else {
                for (sub_rel, is_r) in [(rel, r0), (rel + 4, r1)] {
                    if is_r {
                        // SAFETY: 4-byte aligned reference slot on 32-bit targets.
                        unsafe {
                            let val = (*src_bytes.add(sub_rel).cast::<AtomicPtr<ObjectHeader>>())
                                .load(Ordering::Relaxed);
                            (*dst_bytes.add(sub_rel).cast::<AtomicPtr<ObjectHeader>>())
                                .store(val, Ordering::Relaxed);
                        }
                    } else {
                        // SAFETY: 4-byte aligned non-reference slot on 32-bit targets.
                        unsafe {
                            let val = (*src_bytes.add(sub_rel).cast::<AtomicU32>())
                                .load(Ordering::Relaxed);
                            (*dst_bytes.add(sub_rel).cast::<AtomicU32>())
                                .store(val, Ordering::Relaxed);
                        }
                    }
                }
            }
            rel += 8;
        }
    }

    /// Copies `payload_len` bytes from `src` to `dst` using strictly atomic loads/stores that
    /// preserve pointer provenance (for Miri strict provenance) and avoid Rust/LLVM data-race UB
    /// against concurrent mutator field writes and concurrent GC marker reads on `dst`.
    ///
    /// # Safety
    /// Both `src` and `dst` must point to live, rooted, 16-byte-aligned flat objects whose
    /// descriptor is `desc` with granule-aligned `aligned_payload_len` (a multiple of 8 bytes).
    unsafe fn copy_flat_payload_atomic(
        src: *const ObjectHeader,
        dst: *mut ObjectHeader,
        desc: &crate::header::TypeDescriptor,
        aux: u32,
        aligned_payload_len: usize,
    ) {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::{AtomicPtr, Ordering};

        if aligned_payload_len == 0 {
            return;
        }
        let src_bytes = ObjectHeader::payload_ptr(src.cast_mut());
        let dst_bytes = ObjectHeader::payload_ptr(dst);

        match desc.kind {
            FlatObjectKind::ReferenceArray => {
                let len = aux as usize;
                let src_ptrs = src_bytes.cast::<AtomicPtr<ObjectHeader>>();
                let dst_ptrs = dst_bytes.cast::<AtomicPtr<ObjectHeader>>();
                for i in 0..len {
                    // SAFETY: `i < aux` lies within both `ReferenceArray` payloads.
                    unsafe {
                        let val = (*src_ptrs.add(i)).load(Ordering::Relaxed);
                        (*dst_ptrs.add(i)).store(val, Ordering::Relaxed);
                    }
                }
            }
            FlatObjectKind::PrimitiveArray { .. } => {
                let words = aligned_payload_len / 8;
                let src_words = src_bytes.cast::<AtomicU64>();
                let dst_words = dst_bytes.cast::<AtomicU64>();
                for i in 0..words {
                    // SAFETY: `aligned_payload_len` is granule-aligned (multiple of 16 bytes) and
                    // lies within both `src` and `dst` allocations.
                    unsafe {
                        let val = (*src_words.add(i)).load(Ordering::Relaxed);
                        (*dst_words.add(i)).store(val, Ordering::Relaxed);
                    }
                }
            }
            FlatObjectKind::Instance => {
                // SAFETY: caller guarantees `src` and `dst` are live instances matching `desc`
                // with at least `aligned_payload_len` granule-aligned payload bytes.
                unsafe {
                    Self::copy_instance_payload_atomic(
                        src_bytes,
                        dst_bytes,
                        desc,
                        aligned_payload_len,
                    );
                }
            }
        }
    }

    /// Synchronously clones a flat JVM object or array directly into Immix storage without blocking
    /// recovery, preserving exact payload contents while issuing a fresh unlocked header.
    ///
    /// Returns [`Error::OutOfMemory`] when the non-blocking fast path cannot reserve bytes or a
    /// TLAB/arena block (or for `java.lang.ref.Reference` subclasses) so the caller can fall back
    /// to [`Self::alloc_flat_clone_rooted_async`].
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if non-blocking allocation cannot be satisfied immediately.
    ///
    /// # Safety
    /// `src` must point to a valid, rooted flat JVM `ObjectHeader` belonging to this collector.
    pub unsafe fn alloc_flat_clone_try_fast(
        &self,
        src: HeapRef,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        // SAFETY: caller guarantees `src` is a live rooted flat JVM header.
        let (type_id, aux, desc, total_size, has_refs) = unsafe {
            let hdr = &*src.0;
            if hdr.is_reference_object() {
                return Err(Error::OutOfMemory);
            }
            let Some(desc) = self.types.get(hdr.type_id) else {
                return Err(Error::OutOfMemory);
            };
            let total = desc.total_alloc_size_from_header(hdr);
            let aux = if desc.kind == FlatObjectKind::Instance {
                0
            } else {
                hdr.aux
            };
            let refs = match desc.kind {
                FlatObjectKind::Instance => !desc.ref_offsets.is_empty(),
                FlatObjectKind::ReferenceArray => aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (hdr.type_id, aux, desc, total, refs)
        };
        let (dst, slot) = self.alloc_flat_raw(total_size, type_id, aux, 0, false, true)?;
        let aligned_total = align_granule(total_size.max(HEADER_SIZE));
        let aligned_payload_len = aligned_total.saturating_sub(HEADER_SIZE);
        if aligned_payload_len > 0 {
            // SAFETY: both `src` and `dst` are rooted live flat allocations of `aligned_total` bytes.
            unsafe {
                Self::copy_flat_payload_atomic(src.0, dst, desc, aux, aligned_payload_len);
            }
        }
        if has_refs && aligned_payload_len > 0 {
            // SAFETY: `dst` is a rooted live flat allocation of `aligned_total` bytes.
            unsafe {
                self.arena
                    .mark_card_range_for_addr(dst, HEADER_SIZE, aligned_total);
            }
        }
        if has_refs {
            self.enqueue_trace_children_if_active(dst);
        }
        Ok((dst, slot))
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
        let (type_id, aux, is_ref, desc, total_size, has_refs) = unsafe {
            let hdr = &*src.0;
            let Some(desc) = self.types.get(hdr.type_id) else {
                return Err(Error::OutOfMemory);
            };
            let total = desc.total_alloc_size_from_header(hdr);
            let aux = if desc.kind == FlatObjectKind::Instance {
                0
            } else {
                hdr.aux
            };
            let refs = match desc.kind {
                FlatObjectKind::Instance => !desc.ref_offsets.is_empty(),
                FlatObjectKind::ReferenceArray => aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (
                hdr.type_id,
                aux,
                hdr.is_reference_object(),
                desc,
                total,
                refs,
            )
        };
        let extra_flags = if is_ref { IS_REFERENCE_BIT } else { 0 };
        let (dst, slot) = self
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, extra_flags)
            .await?;
        let aligned_total = align_granule(total_size.max(HEADER_SIZE));
        let aligned_payload_len = aligned_total.saturating_sub(HEADER_SIZE);
        if aligned_payload_len > 0 {
            // SAFETY: both `src` and `dst` are rooted live flat allocations of `aligned_total` bytes.
            unsafe {
                Self::copy_flat_payload_atomic(src.0, dst, desc, aux, aligned_payload_len);
            }
        }
        if has_refs && aligned_payload_len > 0 {
            // SAFETY: `dst` is a rooted live flat allocation of `aligned_total` bytes.
            unsafe {
                self.arena
                    .mark_card_range_for_addr(dst, HEADER_SIZE, aligned_total);
            }
        }
        if has_refs {
            self.enqueue_trace_children_if_active(dst);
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

        let pretenure_leaf =
            (extra_flags & IS_REFERENCE_BIT) == 0 && self.types.is_leaf_pretenured(type_id);

        let publish_flat = |header: *mut ObjectHeader, large: Option<LargeAllocation<'_>>| {
            let old = pretenure_leaf && large.is_some();
            let generation_flag = if old { OLD_BIT } else { 0 };
            let large_flags = large.as_ref().map_or(0, LargeAllocation::header_flags);
            let already_zeroed = large
                .as_ref()
                .is_some_and(|allocation| allocation.already_zeroed);
            let mark_word =
                self.current_alloc_mark_word() | extra_flags | generation_flag | large_flags;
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
            if let Some(allocation) = large {
                allocation.publish();
            } else {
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
            if old {
                self.old_gen_bytes.fetch_add(aligned, Ordering::Relaxed);
            }
            self.live_objects.fetch_add(1, Ordering::Relaxed);
            if self.satb_active.load(Ordering::Relaxed) != 0
                && self.active_kind.load(Ordering::Relaxed) != 0
            {
                self.shade_type_mirror_if_unloadable(type_id);
            }
            (header, root_slot)
        };

        if aligned <= MAX_IMMIX_OBJECT_SIZE {
            // V8-style leaf pretenuring: route high-survival reference-free leaf objects directly
            // into `old_recyclable_blocks` (`OLD_BIT` set) when an old recyclable block has a fit!
            if pretenure_leaf
                && let Some(pair) = self.try_alloc_pretenured_immix(
                    aligned,
                    type_id,
                    aux,
                    extra_flags,
                    register_root,
                )
            {
                return Ok(pair);
            }
            let run_tlab = |tlab: &mut Tlab,
                            slot: &MutatorSlot,
                            attach_for_publish: bool|
             -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
                if tlab.remaining_bytes() < aligned {
                    if allow_recovery {
                        tlab.refill(self, slot, aligned, false)?;
                    } else {
                        tlab.refill_no_recovery(self, slot, aligned)?;
                    }
                }
                let _publish_attach = attach_for_publish.then(|| {
                    let prev = slot.attach();
                    DetachSlot(slot, prev)
                });
                let Some(raw) = tlab.alloc_fast_uncounted(aligned) else {
                    return Err(Error::OutOfMemory);
                };
                Ok(publish_flat(raw.cast::<ObjectHeader>(), None))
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
            let initial_gen = if pretenure_leaf { GEN_OLD } else { GEN_YOUNG };
            let allocation = match self.arena.reserve_large_in_generation(
                aligned,
                HEADER_SIZE,
                aligned,
                born_cycle,
                tams_cycle,
                initial_gen,
            ) {
                Ok(allocation) => allocation,
                Err(err) => {
                    self.release_managed_bytes(aligned);
                    return Err(err);
                }
            };
            Ok(publish_flat(allocation.header, Some(allocation)))
        }
    }

    /// Attempts lock-avoiding (`try_lock`) direct old-generation allocation for a pretenured
    /// reference-free leaf object into `arena.acquire_old_recyclable_block()` (`OLD_BIT` set).
    /// Returns `None` without stalling if `old_tlab` is contended or no old recyclable block fits.
    fn try_alloc_pretenured_immix(
        &self,
        aligned: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
        register_root: bool,
    ) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        let Ok(mut old) = self.old_tlab.try_lock() else {
            return None;
        };
        let remaining = if old.cursor.is_null() {
            0
        } else {
            (old.limit as usize).saturating_sub(old.cursor as usize)
        };
        if remaining < aligned {
            let mut found_hole = false;
            if !old.block.is_null() {
                while let Some((start_line, end_line)) =
                    // SAFETY: `old.block` is exclusively held by `old_tlab`.
                    unsafe { (&*old.block).next_free_hole(old.next_hole_line) }
                {
                    old.next_hole_line = end_line;
                    if (end_line - start_line) * LINE_SIZE >= aligned {
                        let base = old.block.cast::<u8>();
                        // SAFETY: lines lie inside `[FIRST_USABLE_LINE..LINES_PER_BLOCK)`.
                        old.cursor = unsafe { base.add(start_line * LINE_SIZE) };
                        // SAFETY: `end_line <= LINES_PER_BLOCK`.
                        old.limit = unsafe { base.add(end_line * LINE_SIZE) };
                        found_hole = true;
                        break;
                    }
                }
            }
            if !found_hole {
                old.retire();
                while let Some(blk) = self.arena.acquire_old_recyclable_block() {
                    // SAFETY: exclusively claimed `GEN_OLD` recyclable block.
                    let hole = unsafe { (&*blk).next_free_hole(FIRST_USABLE_LINE) };
                    if let Some((start_line, end_line)) = hole
                        && (end_line - start_line) * LINE_SIZE >= aligned
                    {
                        old.block = blk;
                        old.next_hole_line = end_line;
                        let base = blk.cast::<u8>();
                        // SAFETY: valid line bounds inside the 64 KiB block.
                        old.cursor = unsafe { base.add(start_line * LINE_SIZE) };
                        // SAFETY: valid line bounds inside the 64 KiB block.
                        old.limit = unsafe { base.add(end_line * LINE_SIZE) };
                        found_hole = true;
                        break;
                    }
                    // No hole large enough; mark full so next Full GC can reconsider.
                    // SAFETY: exclusively claimed block.
                    unsafe {
                        (&*blk).state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                }
            }
            if !found_hole {
                return None;
            }
        }
        let raw = old.cursor;
        // SAFETY: checked `limit - cursor >= aligned` inside `old.block`.
        old.cursor = unsafe { raw.add(aligned) };
        let header = raw.cast::<ObjectHeader>();
        let mark_word = self.current_alloc_mark_word() | extra_flags | OLD_BIT;
        // SAFETY: `raw` is a fresh 16-byte-aligned slice inside `old.block` (`GEN_OLD`).
        unsafe {
            if aligned > HEADER_SIZE {
                std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, aligned - HEADER_SIZE);
            }
            (*header).init(mark_word, type_id, aux);
            let blk = &*old.block;
            let offset = (raw as usize) & BLOCK_MASK;
            blk.set_object_start(offset);
            blk.charged_bytes.fetch_add(aligned, Ordering::Relaxed);
            blk.object_count.fetch_add(1, Ordering::Relaxed);
        }
        let root_slot = if register_root {
            self.insert_global_root(header)
        } else {
            GlobalRootSlot::from_usize(0)
        };
        self.live_objects.fetch_add(1, Ordering::Relaxed);
        self.old_gen_bytes.fetch_add(aligned, Ordering::Relaxed);
        drop(old);
        if self.satb_active.load(Ordering::Relaxed) != 0
            && self.active_kind.load(Ordering::Relaxed) != 0
        {
            self.shade_type_mirror_if_unloadable(type_id);
        }
        Some((header, root_slot))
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

        // Assign a unique 36-bit ObjectId eagerly on Rust Gc<T> allocations (1 thread-local add)
        // so stale-edge checks and post-reclamation `Gc::identity()` never dereference dead memory.
        // Mask with `ID_HASH_VALUE_MASK` BEFORE the zero-sentinel check so multiples of `2^36`
        // never store `0` into `mark_word` with `HASH_BIT` set.
        let raw_id =
            ObjectId::allocate().map_or(1, |id| id.to_i64().cast_unsigned()) & ID_HASH_VALUE_MASK;
        let raw_id = if raw_id == 0 { 1 } else { raw_id };
        let base_flags = RUST_KIND_BIT | drop_flag | HASH_BIT | (raw_id << ID_HASH_SHIFT);

        let publish_in_place = |header: *mut ObjectHeader,
                                large: Option<LargeAllocation<'_>>,
                                mut value: T|
         -> (*mut ObjectHeader, GlobalRootSlot) {
            let large_flags = large.as_ref().map_or(0, LargeAllocation::header_flags);
            let mark_word = self.current_alloc_mark_word() | base_flags | large_flags;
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

            // Publish the initialized payload before another thread can recover this address.
            if let Some(allocation) = large {
                allocation.publish();
            } else {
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
            // enqueue them to trace their children directly (bypassing the TAMS skip on `header`
            // itself) so any child in sweepable blocks is guaranteed to be marked!
            if T::may_contain_gc_references() {
                self.enqueue_trace_children_if_active(header);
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
                        tlab.refill_no_recovery(self, slot, total_size)?;
                    }
                }
                let _publish_attach = attach_for_publish.then(|| {
                    let prev = slot.attach();
                    DetachSlot(slot, prev)
                });
                let Some(raw) = tlab.alloc_fast_uncounted(total_size) else {
                    return Err(Error::OutOfMemory);
                };
                let header = raw.cast::<ObjectHeader>();
                let Some(val) = value_opt.take() else {
                    return Err(Error::OutOfMemory);
                };
                let result = publish_in_place(header, None, val);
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
            let allocation = match self.arena.reserve_large_in_generation(
                total_size, align, charged, born_cycle, tams_cycle, GEN_YOUNG,
            ) {
                Ok(allocation) => allocation,
                Err(err) => {
                    self.release_managed_bytes(charged);
                    return Err((err, data));
                }
            };
            Ok(publish_in_place(allocation.header, Some(allocation), data))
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
        let total = self
            .cumulative_allocated
            .fetch_add(bytes as u64, Ordering::Relaxed)
            .saturating_add(bytes as u64);
        // Sample allocation rate & recompute lock-free pacing thresholds once per stride (~256 KiB).
        let next_sample = self.pacing_next_sample_bytes.load(Ordering::Relaxed);
        if total >= next_sample
            && self
                .pacing_next_sample_bytes
                .compare_exchange(
                    next_sample,
                    total.saturating_add(crate::pacing::ALLOC_SAMPLE_STRIDE_BYTES),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            && let Ok(mut pacing) = self.pacing.try_lock()
        {
            let live = self.managed_bytes.load(Ordering::Relaxed);
            let thresholds =
                pacing.sample_allocation(&self.config, total, live, crate::diagnostics::now());
            self.publish_pacing_thresholds(thresholds);
        }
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

    /// Prepares headroom before a TLAB refill, triggering concurrent GC proactively via
    /// ZGC/Go adaptive pacing, performing smooth Go-style proportional mutator assist while a
    /// cycle is active, or recovering headroom when approaching hard `max_heap_bytes`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `min_bytes` exceeds `max_heap_bytes` even after collection.
    #[cfg(test)]
    pub(crate) fn prepare_tlab_refill(&self, min_bytes: usize, check_budget: bool) -> Result<()> {
        self.prepare_tlab_refill_with_retire(min_bytes, check_budget, || {})
    }

    /// Ensures heap headroom (budget recovery + proactive pacing + bounded mutator assist),
    /// invoking `retire_cached` strictly before entering synchronous collection recovery
    /// (`make_room`) or mutator GC assist (`step`) so locally cached empty TLAB blocks are
    /// returned to sweepable state before GC work runs.
    pub(crate) fn prepare_tlab_refill_with_retire(
        &self,
        min_bytes: usize,
        check_budget: bool,
        retire_cached: impl FnOnce(),
    ) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        let has_cell_guards = crate::cell::has_guards();
        let live = self.managed_bytes.load(Ordering::Relaxed);
        if limit != usize::MAX
            && check_budget
            && !has_cell_guards
            && live.saturating_add(min_bytes) > limit
        {
            retire_cached();
            self.make_room(min_bytes)?;
            return Ok(());
        }
        if self.config.allocation_threshold == usize::MAX {
            return Ok(());
        }

        let occupancy_trigger = self.pacing_occupancy_trigger.load(Ordering::Relaxed);
        let soft_target = self.pacing_soft_heap_target.load(Ordering::Relaxed);
        let projected = live.saturating_add(min_bytes);
        let debt = self.allocation_debt.load(Ordering::Relaxed);
        let debt_trigger = self.pacing_debt_trigger.load(Ordering::Relaxed);
        let effective_cap = self
            .config
            .soft_max_heap_bytes
            .min(self.config.max_heap_bytes);
        let min_proactive_debt = (debt_trigger / 4).min(effective_cap / 8).max(BLOCK_SIZE);

        let cycle_requested = if debt >= min_proactive_debt
            && projected >= occupancy_trigger
            && !self.cycle_active.load(Ordering::Relaxed)
        {
            self.allocation_debt.store(0, Ordering::Relaxed);
            if let Ok(mut pacing) = self.pacing.try_lock() {
                pacing.record_request();
            }
            self.request_collection_with_reason(
                CollectionKind::Young,
                crate::diagnostics::CycleTriggerReason::HeapOccupancy,
            );
            true
        } else {
            false
        };

        // Smooth proportional mutator assist while a concurrent cycle is active (or pending in
        // cooperative mode with no background workers to wake up and start it), never while
        // holding a managed cell guard to preserve lock ordering with `RwLock::trace`.
        let has_workers = self.registered_workers() > 0;
        let assist_needed = !has_cell_guards
            && (self.cycle_active.load(Ordering::Acquire)
                || (!has_workers
                    && (cycle_requested || {
                        let cycle = lock(&self.cycle);
                        cycle.pending_young || cycle.pending_full
                    })));
        if assist_needed {
            retire_cached();
            let steps = crate::pacing::PacingController::assist_steps_for_refill(
                &self.config,
                live,
                min_bytes,
                occupancy_trigger,
                soft_target,
                has_workers,
            );
            for step_idx in 0..steps {
                if step_idx > 0 && !self.cycle_active.load(Ordering::Acquire) {
                    break;
                }
                let assist_start = self.diagnostics_timestamp();
                let idle = {
                    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
                    let _stall = self.pause_recorder().map(|recorder| {
                        recorder.record_stall(crate::pause_recorder::StallKind::AllocationAssist)
                    });
                    self.step()
                };
                self.record_mutator_assist_latency(assist_start);
                if idle {
                    break;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn acquire_empty_block_batch_with_recovery(
        &self,
        out: &mut [*mut BlockHeader],
    ) -> Result<usize> {
        let allow_batch = self.config.max_heap_bytes == usize::MAX
            || self.config.max_heap_bytes >= 32 * 1024 * 1024;
        if !allow_batch || out.len() <= 1 {
            let blk = self.acquire_empty_block_with_recovery()?;
            if let Some(slot) = out.first_mut() {
                *slot = blk;
                return Ok(1);
            }
            return Ok(0);
        }
        let tams = self.current_tams_cycle_id();
        if let Ok(count) = self.arena.acquire_empty_block_batch(tams, out) {
            return Ok(count);
        }
        let blk = self.acquire_empty_block_with_recovery()?;
        if let Some(slot) = out.first_mut() {
            *slot = blk;
            return Ok(1);
        }
        Ok(0)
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
        let debt_trigger = self.pacing_debt_trigger.load(Ordering::Relaxed);
        if debt >= debt_trigger {
            self.allocation_debt.store(0, Ordering::Relaxed);
            if !self.cycle_active.load(Ordering::Relaxed) {
                if let Ok(mut pacing) = self.pacing.try_lock() {
                    pacing.record_request();
                }
                self.request_collection_with_reason(
                    CollectionKind::Young,
                    crate::diagnostics::CycleTriggerReason::AllocationDebt,
                );
            }
            return;
        }
        if self.cycle_active.load(Ordering::Relaxed) {
            return;
        }
        let occupancy_trigger = self.pacing_occupancy_trigger.load(Ordering::Relaxed);
        let live = self.managed_bytes.load(Ordering::Relaxed);
        let effective_cap = self
            .config
            .soft_max_heap_bytes
            .min(self.config.max_heap_bytes);
        let committed_trigger = effective_cap != usize::MAX
            && effective_cap >= BLOCK_SIZE * 4
            && self.arena.committed_blocks().saturating_mul(BLOCK_SIZE)
                >= crate::pacing::mul_percent(effective_cap, 82);
        // Require a minimum allocation debt before re-triggering a proactive occupancy/committed
        // cycle so steady-state workloads with >82% committed blocks never thrash synchronous GC
        // on every 64 KiB TLAB refill (hard `max_heap_bytes` safety is enforced in `make_room()`).
        let min_proactive_debt = (debt_trigger / 4).min(effective_cap / 8).max(BLOCK_SIZE);
        if debt >= min_proactive_debt && (live >= occupancy_trigger || committed_trigger) {
            self.allocation_debt.store(0, Ordering::Relaxed);
            if let Ok(mut pacing) = self.pacing.try_lock() {
                pacing.record_request();
            }
            self.request_collection_with_reason(
                CollectionKind::Young,
                crate::diagnostics::CycleTriggerReason::HeapOccupancy,
            );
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
            // Even when a single allocation exceeds `max_heap_bytes`, run full GC first so all
            // softly-reachable `SoftReference`s are guaranteed to be cleared before
            // `OutOfMemoryError` is thrown (per `java.lang.ref.SoftReference` specification).
            self.retire_idle_and_self_tlabs();
            self.collect_full()?;
            self.collect_full()?;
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
        let stall_start = self.diagnostics_timestamp();
        let res = self.make_room_recovery(size, limit);
        self.record_allocation_stall_latency(stall_start);
        res
    }

    fn make_room_recovery(&self, size: usize, limit: usize) -> Result<()> {
        self.retire_idle_and_self_tlabs();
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
            // Even when a single allocation exceeds `max_heap_bytes`, run full GC first so all
            // softly-reachable `SoftReference`s are guaranteed to be cleared before
            // `OutOfMemoryError` is thrown (per `java.lang.ref.SoftReference` specification).
            self.retire_idle_and_self_tlabs();
            self.collect_full_async().await?;
            self.collect_full_async().await?;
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
        let stall_start = self.diagnostics_timestamp();
        let res = self.make_room_async_recovery(size, limit).await;
        self.record_allocation_stall_latency(stall_start);
        res
    }

    async fn make_room_async_recovery(&self, size: usize, limit: usize) -> Result<()> {
        self.retire_idle_and_self_tlabs();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Configuration, Gc};

    #[test]
    fn make_room_and_pacing_recovery_paths() {
        // 1. Unbounded collector returns Ok(()) immediately from make_room & make_room_async.
        let unbounded = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .allocation_threshold(usize::MAX)
                .build(),
        );
        assert!(unbounded.make_room(1024).is_ok());
        assert!(unbounded.prepare_tlab_refill(1024, true).is_ok());
        unbounded.record_allocation(512);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut fut = std::pin::pin!(unbounded.make_room_async(1024));
        assert!(matches!(
            fut.as_mut().poll(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));

        // 2. Bounded collector: size > limit returns OutOfMemory, recovery after dead garbage succeeds,
        //    recovery with live pinned data fails with OutOfMemory.
        let bounded = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .allocation_threshold(64 * 1024)
                .max_heap_bytes(256 * 1024)
                .diagnostics(true)
                .build(),
        );
        assert!(bounded.make_room(512 * 1024).is_err());

        let mut pinned = Vec::new();
        for _ in 0..5 {
            if let Ok(g) = Gc::try_new(&bounded, vec![0u8; 40 * 1024]) {
                pinned.push(g);
            }
        }
        // Heap nearly full with live objects -> make_room and make_room_async both fail with OOM.
        assert!(bounded.make_room(200 * 1024).is_err());
        let mut oom_async = std::pin::pin!(bounded.make_room_async(200 * 1024));
        let oom_res = loop {
            match oom_async.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(res) => break res,
                std::task::Poll::Pending => std::thread::yield_now(),
            }
        };
        assert!(oom_res.is_err());

        // Drop live objects -> make_room_recovery frees space and succeeds!
        drop(pinned);
        assert!(bounded.make_room(180 * 1024).is_ok());

        // Trigger proactive occupancy/debt pacing & mutator assist in `prepare_tlab_refill`.
        bounded.allocation_debt.store(128 * 1024, Ordering::Relaxed);
        assert!(bounded.prepare_tlab_refill(128 * 1024, false).is_ok());
        bounded.check_pacing_trigger(256 * 1024);
    }
}
