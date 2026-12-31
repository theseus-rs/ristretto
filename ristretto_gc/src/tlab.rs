//! Thread-Local Allocation Buffer ([`Tlab`]), mutator fast-path runtime state,
//! and async/sync [`ExecutionContext`] lifecycle guard.
//!
//! `Tlab` has a fixed `#[repr(C)]` layout so the Cranelift JIT (Milestone 3) can emit
//! 4-instruction inline bump-pointer allocation, 2-instruction flat card marks, and
//! 1-instruction safepoint polls directly from a single pinned `*mut Tlab` register.

use crate::arena::{
    BLOCK_STATE_FULL, BlockHeader, FIRST_USABLE_LINE, LINE_SIZE, LINES_PER_BLOCK,
    MAX_IMMIX_OBJECT_SIZE, MIN_PREFERRED_HOLE_BYTES,
};
use crate::collector::GarbageCollector;
use crate::error::{Error, Result};
use crate::handles::{HandleScope, RootStatistics, ShadowFrame};
use crate::handshake::{AttachToken, MUTATOR_DETACHED, MutatorSlot};
use crate::header::{HEADER_SIZE, HeapRef, ObjectHeader, align_granule};
use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll};

/// Number of fresh empty 64 KiB Immix blocks cached per mutator TLAB to amortize global
/// `Arena::contiguous` lock acquisitions under heavy multi-threaded allocation.
const TLAB_EMPTY_CACHE_CAP: usize = 4;

/// JIT-accessible Thread-Local Allocation Buffer and barrier/safepoint state.
///
/// Field offsets are part of the internal JIT ABI contract.
#[repr(C)]
pub struct Tlab {
    /// Next 16-byte-aligned free address in the current Immix block/hole.
    pub cursor: *mut u8,
    /// Exclusive upper bound of the current contiguous bump span (`cursor <= limit`).
    pub limit: *mut u8,
    /// Enclosing 64 KiB Immix block header (null when no block is held).
    pub block: *mut BlockHeader,
    /// Cached `mark_word` base written into freshly allocated headers (includes current mark color
    /// when concurrent marking is active so new objects are allocated black at zero extra cost).
    pub alloc_mark_word: u64,
    /// Biased flat card-table pointer (`card_table - (arena_base >> 9)` on Native Unix,
    /// null on Wasm32/Miri).
    pub card_table_bias: *mut u8,
    /// Pointer to collector's `satb_active: AtomicU8` (1-byte check in JIT write barrier).
    pub satb_active_ptr: *const AtomicU8,
    /// Pointer to this mutator's `safepoint_flag: AtomicU8` (1-byte check in JIT loops).
    pub safepoint_flag_ptr: *const AtomicU8,
    /// Head of this thread's JIT linked [`ShadowFrame`] chain.
    pub shadow_frame_top: *const ShadowFrame,
    /// Next line index to probe when carving holes from a recyclable block.
    pub next_hole_line: usize,
    /// Cached live-line epoch byte for the current recyclable block.
    pub recycle_epoch: u8,
    /// True if `block` is a recyclable block (must scan for free-line holes).
    pub recycling: bool,
    /// Non-atomic byte counter flushed to collector on refill/handshake.
    pub local_alloc_bytes: usize,
    /// Non-atomic object counter flushed to collector on refill/handshake.
    pub local_alloc_objects: usize,
    /// Local fast-path hit counter (diagnostics).
    pub local_hits: u64,
    /// Local slow-path refill counter (diagnostics).
    pub local_refills: u64,
    /// Per-TLAB batch cache of empty 64 KiB blocks (placed after all JIT ABI fields).
    cached_empty_blocks: [*mut BlockHeader; TLAB_EMPTY_CACHE_CAP],
    /// Number of live entries in `cached_empty_blocks[..cached_empty_len]`.
    cached_empty_len: usize,
    /// True when the active recyclable block was acquired via tight-heap small-hole fallback so
    /// subsequent refills continue consuming remaining `< MIN_PREFERRED_HOLE_BYTES` holes in it.
    small_hole_fallback: bool,
}

// SAFETY: `Tlab` is owned exclusively by one mutator (protected by `Mutex` inside `ExecutionContext`
// or thread-confined while attached).
unsafe impl Send for Tlab {}

impl std::fmt::Debug for Tlab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tlab")
            .field("cursor", &self.cursor)
            .field("limit", &self.limit)
            .field("block", &self.block)
            .field("alloc_mark_word", &self.alloc_mark_word)
            .field("recycling", &self.recycling)
            .field("local_alloc_bytes", &self.local_alloc_bytes)
            .field("local_hits", &self.local_hits)
            .field("local_refills", &self.local_refills)
            .finish_non_exhaustive()
    }
}

impl Tlab {
    /// Creates an empty TLAB bound to `collector` and `slot`.
    #[must_use]
    pub fn new(collector: &GarbageCollector, slot: &MutatorSlot) -> Self {
        Self {
            cursor: std::ptr::null_mut(),
            limit: std::ptr::null_mut(),
            block: std::ptr::null_mut(),
            alloc_mark_word: collector.current_alloc_mark_word(),
            card_table_bias: collector.arena().card_table_bias(),
            satb_active_ptr: collector.satb_active_ptr(),
            safepoint_flag_ptr: std::ptr::from_ref(&slot.safepoint_flag),
            shadow_frame_top: std::ptr::null(),
            next_hole_line: FIRST_USABLE_LINE,
            recycle_epoch: 0,
            recycling: false,
            local_alloc_bytes: 0,
            local_alloc_objects: 0,
            local_hits: 0,
            local_refills: 0,
            cached_empty_blocks: [std::ptr::null_mut(); TLAB_EMPTY_CACHE_CAP],
            cached_empty_len: 0,
            small_hole_fallback: false,
        }
    }

    /// Remaining bytes available in the current contiguous bump span.
    #[inline]
    #[must_use]
    pub fn remaining_bytes(&self) -> usize {
        if self.cursor.is_null() {
            0
        } else {
            (self.limit as usize).saturating_sub(self.cursor as usize)
        }
    }

    /// Ultra-fast 4-instruction bump-pointer allocation inside the current TLAB span
    /// without touching `local_alloc_bytes`/`local_alloc_objects` (used by callers that
    /// manage exact block & global accounting themselves, such as `Gc<T>` with external bytes).
    #[inline]
    pub(crate) fn alloc_fast_uncounted(&mut self, size: usize) -> Option<*mut u8> {
        let aligned = align_granule(size);
        let cur = self.cursor;
        let lim = self.limit;
        if cur.is_null() {
            return None;
        }
        let remaining = (lim as usize).saturating_sub(cur as usize);
        (aligned <= remaining).then(|| {
            // SAFETY: `aligned <= remaining` guarantees `cur.add(aligned) <= lim` within the same block.
            self.cursor = unsafe { cur.add(aligned) };
            self.local_hits = self.local_hits.saturating_add(1);
            cur
        })
    }

    /// Ultra-fast 4-instruction bump-pointer allocation inside the current TLAB span.
    ///
    /// Returns `Some(raw_ptr)` pointing to `aligned_size` bytes inside the active block,
    /// or `None` if a refill or LOS allocation is needed.
    #[inline]
    pub fn alloc_fast(&mut self, size: usize) -> Option<*mut u8> {
        let aligned = align_granule(size);
        let ptr = self.alloc_fast_uncounted(aligned)?;
        self.local_alloc_bytes = self.local_alloc_bytes.saturating_add(aligned);
        self.local_alloc_objects = self.local_alloc_objects.saturating_add(1);
        Some(ptr)
    }

    /// Fast-path-only flat JVM allocation (header + zeroed inline payload) that never
    /// triggers refill, safepoints, or blocking recovery. Returns `None` if a refill or
    /// LOS allocation is needed.
    #[inline]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "TLAB cursor is always 16-byte aligned for ObjectHeader"
    )]
    pub fn try_alloc_flat_fast_zeroed(
        &mut self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Option<HeapRef> {
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        if aligned > MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let raw = self.alloc_fast(aligned)?;
        // SAFETY: `raw` is a fresh 16-byte-aligned slice of `aligned` bytes inside `self.block`.
        unsafe {
            if aligned > HEADER_SIZE {
                std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, aligned - HEADER_SIZE);
            }
            let header = raw.cast::<ObjectHeader>();
            (*header).init(self.alloc_mark_word | extra_flags, type_id, aux);
            if !self.block.is_null() {
                let offset = (raw as usize) & crate::arena::BLOCK_MASK;
                (&*self.block).set_object_start(offset);
            }
        }
        Some(HeapRef(raw.cast::<ObjectHeader>()))
    }

    /// Allocates a flat JVM object (header + zeroed inline payload) using TLAB fast path,
    /// falling back to TLAB refill / LOS on slow path.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage is exhausted.
    #[inline]
    pub fn alloc_flat_zeroed(
        &mut self,
        collector: &GarbageCollector,
        slot: &MutatorSlot,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<HeapRef> {
        if let Some(href) = self.try_alloc_flat_fast_zeroed(total_size, type_id, aux, extra_flags) {
            return Ok(href);
        }
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        self.alloc_flat_slow(collector, slot, aligned, type_id, aux, extra_flags)
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "TLAB cursor is always 16-byte aligned for ObjectHeader"
    )]
    fn alloc_flat_slow(
        &mut self,
        collector: &GarbageCollector,
        slot: &MutatorSlot,
        aligned: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<HeapRef> {
        // Flush local accounting & check safepoint handshake before slow allocation.
        self.flush_counters(collector, slot);
        if slot.safepoint_flag.load(Ordering::Acquire) != 0 {
            self.poll_safepoint(collector, slot);
        }
        if aligned > MAX_IMMIX_OBJECT_SIZE {
            // Large Object Space path.
            collector.reserve_managed_bytes(aligned)?;
            let born_cycle = collector.current_cycle_id();
            let tams_cycle = collector.current_tams_cycle_id();
            let allocation = match collector.arena().reserve_large_in_generation(
                aligned,
                HEADER_SIZE,
                aligned,
                born_cycle,
                tams_cycle,
                crate::arena::GEN_YOUNG,
            ) {
                Ok(allocation) => allocation,
                Err(err) => {
                    collector.release_managed_bytes(aligned);
                    return Err(err);
                }
            };
            let header = allocation.header;
            let large_flags = allocation.header_flags();
            let mark_word = collector.current_alloc_mark_word() | large_flags | extra_flags;
            // SAFETY: `header` points to freshly allocated `aligned` bytes.
            unsafe {
                if !allocation.already_zeroed && aligned > HEADER_SIZE {
                    std::ptr::write_bytes(
                        header.cast::<u8>().add(HEADER_SIZE),
                        0,
                        aligned - HEADER_SIZE,
                    );
                }
                (*header).init(mark_word, type_id, aux);
            }
            allocation.publish();
            collector.record_object_allocated(1);
            slot.total_allocated_bytes
                .fetch_add(aligned as u64, Ordering::Relaxed);
            return Ok(HeapRef(header));
        }

        // Refill TLAB (try next hole in recyclable block, else acquire new recyclable/empty block).
        self.refill(collector, slot, aligned, true)?;
        let Some(raw) = self.alloc_fast(aligned) else {
            return Err(Error::OutOfMemory);
        };
        // SAFETY: `raw` is a fresh 16-byte-aligned slice of `aligned` bytes inside `self.block`.
        unsafe {
            if aligned > HEADER_SIZE {
                std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, aligned - HEADER_SIZE);
            }
            let header = raw.cast::<ObjectHeader>();
            (*header).init(self.alloc_mark_word | extra_flags, type_id, aux);
            if !self.block.is_null() {
                let offset = (raw as usize) & crate::arena::BLOCK_MASK;
                (&*self.block).set_object_start(offset);
            }
        }
        Ok(HeapRef(raw.cast::<ObjectHeader>()))
    }

    /// Flushes local byte/object counters to the active block and collector pacing/stats.
    #[inline]
    pub fn flush_counters(&mut self, collector: &GarbageCollector, slot: &MutatorSlot) {
        let bytes = self.local_alloc_bytes;
        let objs = self.local_alloc_objects;
        if bytes != 0 {
            self.local_alloc_bytes = 0;
            if !self.block.is_null() {
                // SAFETY: `self.block` is exclusively held by this TLAB.
                unsafe {
                    (&*self.block)
                        .charged_bytes
                        .fetch_add(bytes, Ordering::Relaxed);
                }
            }
            collector.record_tlab_managed_bytes(bytes);
            slot.total_allocated_bytes
                .fetch_add(bytes as u64, Ordering::Relaxed);
        }
        if objs != 0 {
            self.local_alloc_objects = 0;
            if !self.block.is_null() {
                // SAFETY: `self.block` is exclusively held by this TLAB.
                unsafe {
                    (&*self.block)
                        .object_count
                        .fetch_add(u32::try_from(objs).unwrap_or(u32::MAX), Ordering::Relaxed);
                }
            }
            collector.record_object_allocated(objs);
        }
        let _ = slot;
    }

    /// Retires any unused empty blocks held in this TLAB's local cache so the next GC sweep
    /// returns them cleanly to the arena's free pool.
    pub(crate) fn retire_cached_blocks(&mut self) {
        let count = self.cached_empty_len.min(self.cached_empty_blocks.len());
        if let Some(slots) = self.cached_empty_blocks.get_mut(..count) {
            for slot in slots {
                let blk = std::mem::replace(slot, std::ptr::null_mut());
                if !blk.is_null() {
                    // SAFETY: this TLAB exclusively owns every block in `cached_empty_blocks`.
                    unsafe {
                        (&*blk).state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                }
            }
        }
        self.cached_empty_len = 0;
    }

    /// Retires the active block AND any locally cached empty blocks (used on thread detach,
    /// teardown, and GC pre-sweep retirement).
    pub(crate) fn retire_block_and_cache(
        &mut self,
        collector: &GarbageCollector,
        slot: &MutatorSlot,
    ) {
        self.retire_block(collector, slot);
        self.retire_cached_blocks();
    }

    /// Retires the currently held Immix block (marking it `BLOCK_STATE_FULL` so sweep may visit it).
    pub fn retire_block(&mut self, collector: &GarbageCollector, slot: &MutatorSlot) {
        slot.tlab_epoch.fetch_add(1, Ordering::Release);
        self.flush_counters(collector, slot);
        if !self.block.is_null() {
            // SAFETY: this TLAB exclusively owns `self.block`.
            unsafe {
                (&*self.block)
                    .state
                    .store(BLOCK_STATE_FULL, Ordering::Release);
            }
            self.block = std::ptr::null_mut();
            slot.active_tlab_block
                .store(std::ptr::null_mut(), Ordering::Release);
        }
        self.cursor = std::ptr::null_mut();
        self.limit = std::ptr::null_mut();
        self.recycling = false;
        self.small_hole_fallback = false;
        self.next_hole_line = FIRST_USABLE_LINE;
    }

    /// Refills this TLAB to satisfy an allocation of at least `min_bytes`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if budget and recovery are exhausted.
    pub fn refill(
        &mut self,
        collector: &GarbageCollector,
        slot: &MutatorSlot,
        min_bytes: usize,
        check_budget: bool,
    ) -> Result<()> {
        let refill_start = collector.diagnostics_timestamp();
        let result = self.refill_inner(collector, slot, min_bytes, check_budget);
        collector.record_tlab_refill_latency(refill_start);
        result
    }

    #[inline]
    fn install_recyclable_hole(
        &mut self,
        slot: &MutatorSlot,
        blk: *mut BlockHeader,
        start_line: usize,
        end_line: usize,
        small_hole_fallback: bool,
    ) {
        self.block = blk;
        self.recycling = true;
        self.small_hole_fallback = small_hole_fallback;
        self.next_hole_line = end_line;
        let base = blk.cast::<u8>();
        // SAFETY: valid line bounds inside the 64 KiB block.
        self.cursor = unsafe { base.add(start_line * LINE_SIZE) };
        // SAFETY: valid line bounds inside the 64 KiB block.
        self.limit = unsafe { base.add(end_line * LINE_SIZE) };
        slot.active_tlab_block.store(blk, Ordering::Release);
    }

    #[inline]
    fn install_empty_block(&mut self, slot: &MutatorSlot, blk: *mut BlockHeader) {
        self.block = blk;
        self.recycling = false;
        self.small_hole_fallback = false;
        self.next_hole_line = LINES_PER_BLOCK;
        // Invariant: `blk` is a valid 64 KiB Immix block.
        self.cursor = BlockHeader::payload_start(blk);
        self.limit = BlockHeader::payload_end(blk);
        slot.active_tlab_block.store(blk, Ordering::Release);
    }

    fn refill_inner(
        &mut self,
        collector: &GarbageCollector,
        slot: &MutatorSlot,
        min_bytes: usize,
        check_budget: bool,
    ) -> Result<()> {
        self.local_refills = self.local_refills.saturating_add(1);
        self.flush_counters(collector, slot);
        if slot.safepoint_flag.load(Ordering::Acquire) != 0 {
            self.poll_safepoint(collector, slot);
        }
        self.alloc_mark_word = collector.current_alloc_mark_word();

        let hole_min = min_bytes.max(MIN_PREFERRED_HOLE_BYTES);
        let cur_hole_min = if self.small_hole_fallback {
            min_bytes
        } else {
            hole_min
        };

        // 1. If we currently hold a recyclable block, try advancing to its next free-line hole!
        if self.recycling && !self.block.is_null() {
            // SAFETY: `self.block` is exclusively owned by this TLAB.
            let hole = unsafe {
                (&*self.block).find_free_hole_at_least(self.next_hole_line, cur_hole_min)
            };
            if let Some((start_line, end_line)) = hole {
                let blk = self.block;
                self.install_recyclable_hole(
                    slot,
                    blk,
                    start_line,
                    end_line,
                    self.small_hole_fallback,
                );
                slot.tlab_epoch.fetch_add(1, Ordering::Release);
                return Ok(());
            }
            self.next_hole_line = LINES_PER_BLOCK;
        }

        // 2. Retire current block and ensure heap headroom (pacing + bounded assist + budget),
        //    retiring cached empty blocks right before any synchronous GC/assist work runs.
        self.retire_block(collector, slot);
        collector.prepare_tlab_refill_with_retire(min_bytes, check_budget, || {
            self.retire_cached_blocks();
        })?;
        self.alloc_mark_word = collector.current_alloc_mark_word();

        // 3. Fast lock-free path: if this TLAB already holds a locally cached empty 64 KiB block,
        //    use it immediately (0 mutex locks). Cached blocks are always retired at GC safepoints,
        //    so immediately after sweep `cached_empty_len == 0` and recyclable blocks are still
        //    consumed first before refilling the empty-block batch cache.
        if self.cached_empty_len > 0 {
            self.cached_empty_len -= 1;
            let Some(slot_ref) = self.cached_empty_blocks.get_mut(self.cached_empty_len) else {
                return Err(Error::OutOfMemory);
            };
            let cached = std::mem::replace(slot_ref, std::ptr::null_mut());
            // Refresh post-RootScan TAMS cycle stamp so concurrent marking treats it as black.
            // SAFETY: this TLAB exclusively owns `cached`.
            unsafe {
                (&*cached)
                    .tams_cycle_id
                    .store(collector.current_tams_cycle_id(), Ordering::Release);
            }
            self.install_empty_block(slot, cached);
            return Ok(());
        }

        // 4. Prefer a recyclable young or sparse old block with a reasonably large contiguous hole,
        //    else claim a fresh batch of empty 64 KiB blocks.
        if let Some((blk, start_line, end_line)) = collector
            .arena()
            .acquire_recyclable_block_for_size(hole_min, collector.current_tams_cycle_id())
        {
            self.install_recyclable_hole(slot, blk, start_line, end_line, false);
            return Ok(());
        }

        // 5. Acquire a fresh batch of empty 64 KiB Immix blocks under one lock acquisition.
        let mut batch = [std::ptr::null_mut(); TLAB_EMPTY_CACHE_CAP];
        let blk = match collector.acquire_empty_block_batch_with_recovery(&mut batch) {
            Ok(n) if n >= 1 => {
                let count = n.min(batch.len());
                if let Some(extras) = batch.get(1..count) {
                    for &extra in extras {
                        if let Some(dst) = self.cached_empty_blocks.get_mut(self.cached_empty_len) {
                            *dst = extra;
                            self.cached_empty_len += 1;
                        }
                    }
                }
                batch[0]
            }
            Ok(_) => return Err(Error::OutOfMemory),
            Err(err) => {
                // Tight bounded heap fallback: accept any smaller hole >= min_bytes before OOM.
                if hole_min > min_bytes
                    && let Some((blk, start_line, end_line)) =
                        collector.arena().acquire_recyclable_block_for_size(
                            min_bytes,
                            collector.current_tams_cycle_id(),
                        )
                {
                    self.install_recyclable_hole(slot, blk, start_line, end_line, true);
                    return Ok(());
                }
                return Err(err);
            }
        };
        self.install_empty_block(slot, blk);
        Ok(())
    }

    /// Non-blocking refill path used when `allow_recovery == false` (`try_new_once`, async paths):
    /// reuses remaining holes or recyclable young/old blocks before claiming a fresh empty block,
    /// without invoking synchronous collection recovery or pacing assists.
    pub(crate) fn refill_no_recovery(
        &mut self,
        collector: &GarbageCollector,
        slot: &MutatorSlot,
        min_bytes: usize,
    ) -> Result<()> {
        self.local_refills = self.local_refills.saturating_add(1);
        self.flush_counters(collector, slot);
        self.alloc_mark_word = collector.current_alloc_mark_word();
        let hole_min = min_bytes.max(MIN_PREFERRED_HOLE_BYTES);
        let cur_hole_min = if self.small_hole_fallback {
            min_bytes
        } else {
            hole_min
        };

        if self.recycling && !self.block.is_null() {
            // SAFETY: `self.block` is exclusively owned by this TLAB.
            let hole = unsafe {
                (&*self.block).find_free_hole_at_least(self.next_hole_line, cur_hole_min)
            };
            if let Some((start_line, end_line)) = hole {
                let blk = self.block;
                self.install_recyclable_hole(
                    slot,
                    blk,
                    start_line,
                    end_line,
                    self.small_hole_fallback,
                );
                slot.tlab_epoch.fetch_add(1, Ordering::Release);
                return Ok(());
            }
        }

        if self.cached_empty_len > 0 {
            self.retire_block(collector, slot);
            self.cached_empty_len -= 1;
            let Some(slot_ref) = self.cached_empty_blocks.get_mut(self.cached_empty_len) else {
                return Err(Error::OutOfMemory);
            };
            let cached = std::mem::replace(slot_ref, std::ptr::null_mut());
            // SAFETY: this TLAB exclusively owns `cached`.
            unsafe {
                (&*cached)
                    .tams_cycle_id
                    .store(collector.current_tams_cycle_id(), Ordering::Release);
            }
            self.install_empty_block(slot, cached);
            return Ok(());
        }

        if let Some((blk, start_line, end_line)) = collector
            .arena()
            .acquire_recyclable_block_for_size(hole_min, collector.current_tams_cycle_id())
        {
            self.retire_block(collector, slot);
            self.install_recyclable_hole(slot, blk, start_line, end_line, false);
            return Ok(());
        }

        let blk = match collector
            .arena()
            .acquire_empty_block(collector.current_tams_cycle_id())
        {
            Ok(blk) => {
                self.retire_block(collector, slot);
                blk
            }
            Err(err) => {
                if hole_min > min_bytes {
                    if self.recycling && !self.block.is_null() {
                        // SAFETY: `self.block` is still exclusively owned by this TLAB.
                        let hole = unsafe {
                            (&*self.block).find_free_hole_at_least(self.next_hole_line, min_bytes)
                        };
                        if let Some((start_line, end_line)) = hole {
                            let blk = self.block;
                            self.install_recyclable_hole(slot, blk, start_line, end_line, true);
                            slot.tlab_epoch.fetch_add(1, Ordering::Release);
                            return Ok(());
                        }
                    }
                    self.retire_block(collector, slot);
                    if let Some((blk, start_line, end_line)) =
                        collector.arena().acquire_recyclable_block_for_size(
                            min_bytes,
                            collector.current_tams_cycle_id(),
                        )
                    {
                        self.install_recyclable_hole(slot, blk, start_line, end_line, true);
                        return Ok(());
                    }
                } else {
                    self.retire_block(collector, slot);
                }
                return Err(err);
            }
        };
        self.install_empty_block(slot, blk);
        Ok(())
    }

    /// Cold safepoint poll handler invoked when `safepoint_flag != 0`.
    #[cold]
    #[inline(never)]
    pub fn poll_safepoint(&mut self, collector: &GarbageCollector, slot: &MutatorSlot) {
        self.flush_counters(collector, slot);
        if (slot.safepoint_flag.load(Ordering::Acquire) & crate::handshake::SAFEPOINT_GC_BIT) != 0 {
            self.retire_cached_blocks();
        }
        // Retire active block before a root handshake if collector needs sweepable blocks,
        // and always refresh `alloc_mark_word` so allocate-black matches the new phase!
        self.alloc_mark_word = collector.current_alloc_mark_word();
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        slot.acknowledge_self_with_epochs_recorded(
            collector.handshake().epoch_atomic(),
            collector.handshake().fence_epoch_atomic(),
            collector.pause_recorder(),
            |ptr| {
                collector.enqueue_mark_root_if_marking(ptr);
            },
        );
        #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
        slot.acknowledge_self_with_epochs(
            collector.handshake().epoch_atomic(),
            collector.handshake().fence_epoch_atomic(),
            |ptr| {
                collector.enqueue_mark_root_if_marking(ptr);
            },
        );
        collector.handshake().record_mutator_ttsp();
        // Re-read after handshake in case mark color flipped.
        self.alloc_mark_word = collector.current_alloc_mark_word();
        slot.tlab_epoch.fetch_add(1, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Thread-local active ExecutionContext binding (for GC-safe detach & self-handshake)
// ---------------------------------------------------------------------------

/// Deferred JIT TLAB bump state registered while a synchronous Fast-JIT helper runs on the
/// attached mutator thread. Flushed lazily into `slot.tlab` only if Rust code actually accesses
/// the mutator's TLAB, detaches, or executes a GC handshake.
struct PendingJitTlabFlush {
    slot_ptr: *const MutatorSlot,
    cursor: *mut u8,
    span_start: *mut u8,
    alloc_objects: usize,
    shadow_frame_top: *const ShadowFrame,
    flushed: bool,
}

thread_local! {
    static CURRENT_CONTEXT: Cell<*const ExecutionContextInner> = const { Cell::new(std::ptr::null()) };
    static PENDING_JIT_TLAB: Cell<*mut PendingJitTlabFlush> = const { Cell::new(std::ptr::null_mut()) };
}

/// Flushes any deferred JIT TLAB bump state belonging to `slot` into the already-locked `tlab`.
#[inline]
pub(crate) fn flush_pending_jit_tlab_into(tlab: &mut Tlab, slot: &MutatorSlot) {
    let _ = PENDING_JIT_TLAB.try_with(|cell| {
        let ptr = cell.get();
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` points to a live `PendingJitTlabFlush` pinned on the current OS thread's
        // stack by `ExecutionContext::with_lazy_jit_tlab_flush`.
        let pending = unsafe { &mut *ptr };
        if !std::ptr::eq(pending.slot_ptr, slot) {
            return;
        }
        if !pending.flushed {
            pending.flushed = true;
            tlab.shadow_frame_top = pending.shadow_frame_top;
            if pending.cursor != pending.span_start || pending.alloc_objects != 0 {
                debug_assert_eq!(
                    tlab.cursor, pending.span_start,
                    "deferred JIT TLAB flush span_start diverged from slot.tlab.cursor"
                );
                let delta = (pending.cursor as usize).saturating_sub(pending.span_start as usize);
                tlab.cursor = pending.cursor;
                if delta != 0 {
                    tlab.local_alloc_bytes = tlab.local_alloc_bytes.saturating_add(delta);
                }
                if pending.alloc_objects != 0 {
                    tlab.local_alloc_objects = tlab
                        .local_alloc_objects
                        .saturating_add(pending.alloc_objects);
                    tlab.local_hits = tlab
                        .local_hits
                        .saturating_add(u64::try_from(pending.alloc_objects).unwrap_or(u64::MAX));
                }
            }
            slot.tlab_epoch.fetch_add(1, Ordering::Release);
        }
        cell.set(std::ptr::null_mut());
    });
}

#[inline]
fn has_pending_jit_tlab_for(slot: &MutatorSlot) -> bool {
    PENDING_JIT_TLAB
        .try_with(|cell| {
            let ptr = cell.get();
            if ptr.is_null() {
                return false;
            }
            // SAFETY: `ptr` points to a live stack-pinned `PendingJitTlabFlush` on this thread.
            let pending = unsafe { &*ptr };
            !pending.flushed && std::ptr::eq(pending.slot_ptr, slot)
        })
        .unwrap_or(false)
}

/// Flushes any deferred JIT TLAB bump state for `slot` into `slot.tlab` before detaching.
#[inline]
pub(crate) fn flush_pending_jit_tlab_for_slot(slot: &MutatorSlot) {
    if has_pending_jit_tlab_for(slot) {
        let mut guard = slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tlab) = guard.as_mut() {
            flush_pending_jit_tlab_into(tlab, slot);
        }
    }
}

/// Temporarily clears the thread-local `CURRENT_CONTEXT` pointer and returns its previous value.
#[inline]
pub(crate) fn clear_current_context_tls() -> *const ExecutionContextInner {
    CURRENT_CONTEXT
        .try_with(|cell| cell.replace(std::ptr::null()))
        .unwrap_or(std::ptr::null())
}

/// Restores the thread-local `CURRENT_CONTEXT` pointer saved by [`clear_current_context_tls`].
#[inline]
pub(crate) fn restore_current_context_tls(prev: *const ExecutionContextInner) {
    let _ = CURRENT_CONTEXT.try_with(|cell| cell.set(prev));
}

/// Returns the currently attached `MutatorSlot` on this OS thread, if any.
#[inline]
pub(crate) fn current_thread_slot() -> Option<*const MutatorSlot> {
    CURRENT_CONTEXT
        .try_with(|cell| {
            let ptr = cell.get();
            if ptr.is_null() {
                None
            } else {
                // SAFETY: `CURRENT_CONTEXT` is maintained by RAII `AttachGuard` while inner is live.
                let inner = unsafe { &*ptr };
                let state = inner.slot.state.load(Ordering::Acquire);
                if state == MUTATOR_DETACHED || state == crate::handshake::MUTATOR_SCANNING {
                    None
                } else {
                    Some(Arc::as_ptr(&inner.slot))
                }
            }
        })
        .ok()
        .flatten()
}

/// Attempts fast-path TLAB allocation on the current thread's active `ExecutionContext`
/// if it belongs to `collector`.
#[inline]
pub(crate) fn with_current_tlab<R>(
    collector: &GarbageCollector,
    f: impl FnOnce(&mut Tlab, &MutatorSlot) -> R,
) -> Option<R> {
    CURRENT_CONTEXT
        .try_with(|cell| {
            let ptr = cell.get();
            if ptr.is_null() {
                return None;
            }
            // SAFETY: `CURRENT_CONTEXT` is only non-null while `AttachGuard` keeps `inner` alive.
            let inner = unsafe { &*ptr };
            if !std::ptr::eq(Arc::as_ptr(&inner.collector), collector) {
                return None;
            }
            let state = inner.slot.state.load(Ordering::Acquire);
            if state == MUTATOR_DETACHED || state == crate::handshake::MUTATOR_SCANNING {
                return None;
            }
            let mut guard = inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tlab = guard.as_mut()?;
            flush_pending_jit_tlab_into(tlab, &inner.slot);
            inner.slot.tlab_epoch.fetch_add(1, Ordering::Release);
            Some(f(tlab, &inner.slot))
        })
        .ok()
        .flatten()
}

/// Non-blocking variant of [`with_current_tlab`] using `try_lock()`, safe to invoke while
/// holding interpreter stack locks without risk of lock-order inversion.
#[inline]
pub(crate) fn try_with_current_tlab<R>(
    collector: &GarbageCollector,
    f: impl FnOnce(&mut Tlab, &MutatorSlot) -> R,
) -> Option<R> {
    CURRENT_CONTEXT
        .try_with(|cell| {
            let ptr = cell.get();
            if ptr.is_null() {
                return None;
            }
            // SAFETY: `CURRENT_CONTEXT` is only non-null while `AttachGuard` keeps `inner` alive.
            let inner = unsafe { &*ptr };
            if !std::ptr::eq(Arc::as_ptr(&inner.collector), collector) {
                return None;
            }
            let state = inner.slot.state.load(Ordering::Acquire);
            if state == MUTATOR_DETACHED || state == crate::handshake::MUTATOR_SCANNING {
                return None;
            }
            let Ok(mut guard) = inner.slot.tlab.try_lock() else {
                return None;
            };
            let tlab = guard.as_mut()?;
            flush_pending_jit_tlab_into(tlab, &inner.slot);
            inner.slot.tlab_epoch.fetch_add(1, Ordering::Release);
            Some(f(tlab, &inner.slot))
        })
        .ok()
        .flatten()
}

/// Shared inner state of an [`ExecutionContext`].
pub(crate) struct ExecutionContextInner {
    pub(crate) collector: Arc<GarbageCollector>,
    pub(crate) slot: Arc<MutatorSlot>,
}

impl Drop for ExecutionContextInner {
    fn drop(&mut self) {
        let mut guard = self
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tlab) = guard.as_mut() {
            tlab.retire_block_and_cache(&self.collector, &self.slot);
        }
        drop(guard);
        self.slot
            .drain_satb(|ptr| self.collector.enqueue_mark_root(ptr));
        self.slot.state.store(MUTATOR_DETACHED, Ordering::Release);
        self.slot.retired.store(true, Ordering::Release);
    }
}

impl std::fmt::Debug for ExecutionContextInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionContextInner")
            .field("slot", &self.slot)
            .finish_non_exhaustive()
    }
}

/// Registered mutator context owning a [`Tlab`], [`HandleScope`] storage, SATB buffer,
/// and zero-STW handshake registration.
///
/// Use [`ExecutionContext::with`] for synchronous regions and [`ExecutionContext::scope`]
/// for Tokio `async` futures (automatically detaching across `.await` suspension points so
/// parked async tasks never block GC!).
#[derive(Clone, Debug)]
pub struct ExecutionContext {
    inner: Arc<ExecutionContextInner>,
}

struct AttachGuard {
    prev_ctx: *const ExecutionContextInner,
    prev_slot: AttachToken,
    inner: *const ExecutionContextInner,
}

impl AttachGuard {
    #[inline]
    fn enter(inner: &Arc<ExecutionContextInner>) -> Self {
        let ptr = Arc::as_ptr(inner);
        let prev_slot = inner.slot.attach();
        let prev_ctx = CURRENT_CONTEXT
            .try_with(|cell| {
                let old = cell.get();
                cell.set(ptr);
                old
            })
            .unwrap_or(std::ptr::null());
        Self {
            prev_ctx,
            prev_slot,
            inner: ptr,
        }
    }
}

impl Drop for AttachGuard {
    #[inline]
    fn drop(&mut self) {
        let _ = CURRENT_CONTEXT.try_with(|cell| cell.set(self.prev_ctx));
        // SAFETY: `inner` outlives `AttachGuard` (held by caller's `ExecutionContext`).
        let inner = unsafe { &*self.inner };
        // Flush local counters on outer-most leave before decrementing attach depth (including
        // JNI upcalls nested inside inline direct-JNI detaches where `CURRENT_CONTEXT` stayed set
        // while `slot.state` dropped to `0` -> `1`).
        if (self.prev_ctx != self.inner || inner.slot.state.load(Ordering::Acquire) == 1)
            && let Ok(mut guard) = inner.slot.tlab.try_lock()
            && let Some(tlab) = guard.as_mut()
        {
            flush_pending_jit_tlab_into(tlab, &inner.slot);
            tlab.flush_counters(&inner.collector, &inner.slot);
        }
        inner.slot.detach(self.prev_slot);
    }
}

/// Saved mutator attach state across a manual [`ExecutionContext::begin_detach_raw`] /
/// [`ExecutionContext::end_detach_raw`] pair (used by direct compiled JNI stubs).
#[derive(Clone, Copy, Debug)]
pub struct RawDetachState {
    saved_depth: u32,
    prev_tls: *const MutatorSlot,
    prev_ctx: *const ExecutionContextInner,
}

impl ExecutionContext {
    /// Creates and registers a new execution context on `collector`.
    pub(crate) fn new(collector: Arc<GarbageCollector>) -> Self {
        let slot = collector.handshake().register();
        let tlab = Tlab::new(&collector, &slot);
        *slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tlab);
        Self {
            inner: Arc::new(ExecutionContextInner { collector, slot }),
        }
    }

    /// Executes `operation` while this mutator context is attached to the current thread.
    /// Automatically detaches on return or unwind.
    pub fn with<T>(&self, operation: impl FnOnce() -> T) -> T {
        let _guard = AttachGuard::enter(&self.inner);
        operation()
    }

    /// Polls `future` with this mutator attached during each synchronous `poll` slice,
    /// automatically detaching across every `.await` suspension point so parked tasks
    /// never block zero-STW GC handshakes.
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        struct ScopedFuture<'a, F> {
            context: &'a ExecutionContext,
            future: F,
        }
        impl<F: Future> Future for ScopedFuture<'_, F> {
            type Output = F::Output;
            fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                // SAFETY: structural pin projection to `self.future`.
                let this = unsafe { self.get_unchecked_mut() };
                let _guard = AttachGuard::enter(&this.context.inner);
                // SAFETY: `this.future` is pinned as part of `self`.
                unsafe { Pin::new_unchecked(&mut this.future) }.poll(cx)
            }
        }
        ScopedFuture {
            context: self,
            future,
        }
        .await
    }

    /// Runs `operation` with exclusive mutable access to this context's [`Tlab`] and [`MutatorSlot`].
    ///
    /// # Panics
    /// Panics if the context's TLAB was uninitialized (never occurs on constructed contexts).
    #[expect(
        clippy::expect_used,
        reason = "ExecutionContext::new always initializes slot.tlab"
    )]
    pub fn with_tlab<R>(&self, operation: impl FnOnce(&mut Tlab, &MutatorSlot) -> R) -> R {
        let _guard = AttachGuard::enter(&self.inner);
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tlab = guard.as_mut().expect("execution context TLAB initialized");
        flush_pending_jit_tlab_into(tlab, &self.inner.slot);
        self.inner.slot.tlab_epoch.fetch_add(1, Ordering::Release);
        operation(tlab, &self.inner.slot)
    }

    /// Enters a bump-allocated [`HandleScope`] on this mutator's lock-free handle storage.
    pub fn with_handle_scope<R>(&self, operation: impl FnOnce(&mut HandleScope<'_>) -> R) -> R {
        let _guard = AttachGuard::enter(&self.inner);
        let mut scope = HandleScope::enter(&self.inner.slot.handles);
        operation(&mut scope)
    }

    /// Returns a reference to the underlying [`MutatorSlot`] (for JIT/VM frame scanner registration).
    #[must_use]
    pub fn slot(&self) -> &Arc<MutatorSlot> {
        &self.inner.slot
    }

    /// Returns the cumulative number of bytes allocated by this execution context.
    #[must_use]
    pub fn allocated_bytes(&self) -> u64 {
        let flushed = self
            .inner
            .slot
            .total_allocated_bytes
            .load(Ordering::Relaxed);
        let pending = self
            .inner
            .slot
            .tlab
            .try_lock()
            .ok()
            .and_then(|g| g.as_ref().map(|t| t.local_alloc_bytes as u64))
            .unwrap_or(0);
        flushed.saturating_add(pending)
    }

    /// Suspends this thread's active GC attach depth (`state -> MUTATOR_DETACHED`), flushing any
    /// pending JIT TLAB bump-pointer state and running detach hooks. Must be paired with
    /// [`Self::end_detach_raw`] on the same OS thread before returning to attached GC execution.
    #[inline]
    pub fn begin_detach_raw(&self) -> RawDetachState {
        if has_pending_jit_tlab_for(&self.inner.slot) {
            let mut guard = self
                .inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(tlab) = guard.as_mut() {
                flush_pending_jit_tlab_into(tlab, &self.inner.slot);
            }
        }
        crate::handshake::run_detach_hooks();
        let prev_ctx = CURRENT_CONTEXT
            .try_with(|cell| {
                let old = cell.get();
                cell.set(std::ptr::null());
                old
            })
            .unwrap_or(std::ptr::null());
        let (saved_depth, prev_tls) = self.inner.slot.suspend_attach();
        RawDetachState {
            saved_depth,
            prev_tls,
            prev_ctx,
        }
    }

    /// Restores the GC attach state previously suspended by [`Self::begin_detach_raw`].
    ///
    /// # Safety
    /// `state` must come from a paired [`Self::begin_detach_raw`] call on the same `ExecutionContext`
    /// and OS thread.
    #[inline]
    pub unsafe fn end_detach_raw(&self, state: RawDetachState) {
        self.inner
            .slot
            .resume_attach(state.saved_depth, state.prev_tls);
        let _ = CURRENT_CONTEXT.try_with(|cell| cell.set(state.prev_ctx));
    }

    /// Temporarily detaches this thread's active scope across `operation` (such as a nested
    /// `block_in_place` waiting on `Thread.sleep` or class loading) so parked threads never
    /// delay zero-STW GC handshakes.
    pub fn detach_while<R>(&self, operation: impl FnOnce() -> R) -> R {
        struct DetachGuard<'a> {
            ctx: &'a ExecutionContext,
            state: RawDetachState,
        }
        impl Drop for DetachGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: `self.state` came from `begin_detach_raw` on `self.ctx` on this OS thread.
                unsafe {
                    self.ctx.end_detach_raw(self.state);
                }
            }
        }
        let state = self.begin_detach_raw();
        let _guard = DetachGuard { ctx: self, state };
        operation()
    }

    /// Returns a pointer to this context's 1-byte thread-local safepoint handshake flag
    /// (for 1-instruction JIT backedge polls).
    #[inline]
    #[must_use]
    pub fn safepoint_flag_ptr(&self) -> *const AtomicU8 {
        std::ptr::from_ref(&self.inner.slot.safepoint_flag)
    }

    /// Returns a pointer to this context's `MutatorSlot::state` atomic (`0` = detached,
    /// `1..u32::MAX` = attached depth, `u32::MAX` = scanning) for inline direct-JNI detach/reattach.
    #[inline]
    #[must_use]
    pub fn slot_state_ptr(&self) -> *const std::sync::atomic::AtomicU32 {
        std::ptr::from_ref(&self.inner.slot.state)
    }

    /// Returns a pointer to this context's `MutatorSlot::shadow_frame_top` atomic pointer for
    /// lock-free inline publication before native calls.
    #[inline]
    #[must_use]
    pub fn slot_shadow_frame_top_ptr(&self) -> *const std::sync::atomic::AtomicPtr<ShadowFrame> {
        std::ptr::from_ref(&self.inner.slot.shadow_frame_top)
    }

    /// Returns a pointer to this context's `MutatorSlot::tlab_epoch` monotonic counter for
    /// lock-free inline verification that GC/upcalls did not mutate the mutator's TLAB.
    #[inline]
    #[must_use]
    pub fn slot_tlab_epoch_ptr(&self) -> *const portable_atomic::AtomicU64 {
        std::ptr::from_ref(&self.inner.slot.tlab_epoch)
    }

    /// Suspends only `MutatorSlot::state` (`attached -> MUTATOR_DETACHED`) without touching TLS,
    /// returning the saved attach depth for [`Self::resume_attach_state_only`].
    #[inline]
    #[must_use]
    pub fn suspend_attach_state_only(&self) -> u32 {
        self.inner.slot.suspend_state_only()
    }

    /// Restores `MutatorSlot::state` previously suspended by [`Self::suspend_attach_state_only`]
    /// or inline CAS detach, waiting if the collector currently holds `MUTATOR_SCANNING`.
    #[inline]
    pub fn resume_attach_state_only(&self, saved: u32) {
        self.inner.slot.resume_state_only(saved);
    }

    /// Returns the currently installed JIT [`ShadowFrame`] chain head for this context
    /// so nested `execute_fast` invocations chain onto and restore any outer frames.
    #[inline]
    #[must_use]
    pub fn shadow_frame_top(&self) -> *const ShadowFrame {
        self.inner
            .slot
            .shadow_frame_top
            .load(Ordering::Acquire)
            .cast_const()
    }

    /// Copies the active TLAB bump span `(cursor, limit, alloc_mark_word)` out of `slot.tlab`
    /// for lock-free inline JIT allocation while this thread stays attached.
    #[inline]
    #[must_use]
    pub fn jit_tlab_sync_in(&self) -> (*mut u8, *mut u8, u64) {
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_mut().map_or_else(
            || {
                (
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    self.inner.collector.current_alloc_mark_word(),
                )
            },
            |tlab| {
                flush_pending_jit_tlab_into(tlab, &self.inner.slot);
                (tlab.cursor, tlab.limit, tlab.alloc_mark_word)
            },
        )
    }

    /// Flushes JIT-bumped TLAB state and active `ShadowFrame` chain back into `slot.tlab`
    /// before invoking a cold slow-path helper, safepoint poll, or returning to Rust.
    #[inline]
    pub fn jit_tlab_sync_out(
        &self,
        cursor: *mut u8,
        span_start: *mut u8,
        alloc_objects: usize,
        shadow_frame_top: *const ShadowFrame,
    ) {
        self.inner
            .slot
            .shadow_frame_top
            .store(shadow_frame_top.cast_mut(), Ordering::Release);
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tlab) = guard.as_mut() {
            flush_pending_jit_tlab_into(tlab, &self.inner.slot);
            tlab.shadow_frame_top = shadow_frame_top;
            if cursor != span_start || alloc_objects != 0 {
                debug_assert_eq!(
                    tlab.cursor, span_start,
                    "jit_tlab_sync_out span_start diverged from slot.tlab.cursor"
                );
                let delta = (cursor as usize).saturating_sub(span_start as usize);
                tlab.cursor = cursor;
                if delta != 0 {
                    tlab.local_alloc_bytes = tlab.local_alloc_bytes.saturating_add(delta);
                }
                if alloc_objects != 0 {
                    tlab.local_alloc_objects =
                        tlab.local_alloc_objects.saturating_add(alloc_objects);
                    tlab.local_hits = tlab
                        .local_hits
                        .saturating_add(u64::try_from(alloc_objects).unwrap_or(u64::MAX));
                }
                self.inner.slot.tlab_epoch.fetch_add(1, Ordering::Release);
            }
        }
    }

    /// Publishes only the active JIT `ShadowFrame` chain head without touching the TLAB lock.
    ///
    /// Used by synchronous Fast-JIT runtime helpers when no JIT inline TLAB allocations have
    /// occurred since the last sync, ensuring concurrent GC root scans see the caller's live
    /// shadow frames with a single `Release` store.
    #[inline]
    pub fn jit_publish_shadow_frame_top(&self, shadow_frame_top: *const ShadowFrame) {
        self.inner
            .slot
            .shadow_frame_top
            .store(shadow_frame_top.cast_mut(), Ordering::Release);
    }

    /// Returns the per-mutator TLAB modification epoch counter.
    ///
    /// If unchanged across a synchronous runtime helper call (and `alloc_mark_word` has not
    /// changed), the JIT's cached `(tlab_cursor, tlab_limit, alloc_mark_word)` stays valid and
    /// `jit_tlab_sync_in` can be skipped without acquiring `slot.tlab`.
    #[inline]
    #[must_use]
    pub fn jit_tlab_epoch(&self) -> u64 {
        self.inner.slot.tlab_epoch.load(Ordering::Acquire)
    }

    /// Executes `operation` while publishing `shadow_frame_top` lock-free and deferring the
    /// `slot.tlab` mutex flush unless `operation` actually touches this mutator's TLAB, detaches,
    /// or triggers a GC handshake.
    ///
    /// Returns `(output, tlab_mutated)`. When `tlab_mutated` is `false` (and `alloc_mark_word` is
    /// unchanged), the caller can skip `jit_tlab_sync_in` with zero mutex locks on both entry and
    /// exit.
    #[inline]
    pub fn with_lazy_jit_tlab_flush<R>(
        &self,
        cursor: *mut u8,
        span_start: *mut u8,
        alloc_objects: usize,
        shadow_frame_top: *const ShadowFrame,
        operation: impl FnOnce() -> R,
    ) -> (R, bool) {
        struct PendingFlushGuard {
            prev: *mut PendingJitTlabFlush,
        }
        impl Drop for PendingFlushGuard {
            #[inline]
            fn drop(&mut self) {
                let _ = PENDING_JIT_TLAB.try_with(|cell| cell.set(self.prev));
            }
        }

        self.inner
            .slot
            .shadow_frame_top
            .store(shadow_frame_top.cast_mut(), Ordering::Release);
        let needs_flush = cursor != span_start || alloc_objects != 0;
        if needs_flush {
            // Never shadow an already-pending flush from an enclosing frame on this same slot.
            flush_pending_jit_tlab_for_slot(&self.inner.slot);
        }
        let epoch_before = self.inner.slot.tlab_epoch.load(Ordering::Acquire);
        let mut pending = PendingJitTlabFlush {
            slot_ptr: Arc::as_ptr(&self.inner.slot),
            cursor,
            span_start,
            alloc_objects,
            shadow_frame_top,
            flushed: !needs_flush,
        };
        let guard = needs_flush.then(|| {
            let prev = PENDING_JIT_TLAB
                .try_with(|cell| cell.replace(&raw mut pending))
                .unwrap_or(std::ptr::null_mut());
            PendingFlushGuard { prev }
        });
        let out = operation();
        drop(guard);
        let tlab_mutated = (needs_flush && pending.flushed)
            || self.inner.slot.tlab_epoch.load(Ordering::Acquire) != epoch_before;
        (out, tlab_mutated)
    }

    /// Cold JIT safepoint handshake handler: flushes JIT TLAB state and `ShadowFrame` chain,
    /// acknowledges the handshake (scanning `ShadowFrame`s + `FrameRootScanner`, flushing SATB
    /// and counters, refreshing `alloc_mark_word`), and returns the refreshed TLAB tuple.
    #[cold]
    #[inline(never)]
    pub fn jit_poll_safepoint(
        &self,
        cursor: *mut u8,
        span_start: *mut u8,
        alloc_objects: usize,
        shadow_frame_top: *const ShadowFrame,
    ) -> (*mut u8, *mut u8, u64) {
        self.inner
            .slot
            .shadow_frame_top
            .store(shadow_frame_top.cast_mut(), Ordering::Release);
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = if let Some(tlab) = guard.as_mut() {
            flush_pending_jit_tlab_into(tlab, &self.inner.slot);
            tlab.shadow_frame_top = shadow_frame_top;
            if cursor != span_start || alloc_objects != 0 {
                debug_assert_eq!(
                    tlab.cursor, span_start,
                    "jit_poll_safepoint span_start diverged from slot.tlab.cursor"
                );
                let delta = (cursor as usize).saturating_sub(span_start as usize);
                tlab.cursor = cursor;
                if delta != 0 {
                    tlab.local_alloc_bytes = tlab.local_alloc_bytes.saturating_add(delta);
                }
                if alloc_objects != 0 {
                    tlab.local_alloc_objects =
                        tlab.local_alloc_objects.saturating_add(alloc_objects);
                    tlab.local_hits = tlab
                        .local_hits
                        .saturating_add(u64::try_from(alloc_objects).unwrap_or(u64::MAX));
                }
            }
            tlab.poll_safepoint(&self.inner.collector, &self.inner.slot);
            (tlab.cursor, tlab.limit, tlab.alloc_mark_word)
        } else {
            (
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                self.inner.collector.current_alloc_mark_word(),
            )
        };
        drop(guard);
        #[cfg(target_family = "wasm")]
        if self.inner.collector.is_cycle_active() && !crate::cell::has_guards() {
            // Use a plain module-level atomic counter (single-threaded wasm32, no TLS) because
            // `wasm32-wasip3` resets `thread_local!` state across component export calls.
            static WASM_SAFEPOINT_GC_STRIDE: AtomicU8 = AtomicU8::new(0);
            // Adaptively pace incremental GC steps on single-threaded Wasm based on heap occupancy:
            // spread normal Young GCs smoothly over ~2s (~2% CPU, avoiding multi-percent
            // throughput cliffs on interactive frame pacing) while accelerating seamlessly under
            // higher heap occupancy so tight-heap workloads never stall on allocation assists.
            let max_heap = self.inner.collector.max_heap_bytes();
            let mask: u8 = if max_heap == usize::MAX {
                3
            } else {
                let live = self.inner.collector.live_bytes();
                if live >= crate::pacing::mul_percent(max_heap, 75) {
                    1
                } else {
                    3
                }
            };
            let next = WASM_SAFEPOINT_GC_STRIDE
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            if (next & mask) == 0 {
                let _ = self.inner.collector.step();
                let guard = self
                    .inner
                    .slot
                    .tlab
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(tlab) = guard.as_ref() {
                    return (tlab.cursor, tlab.limit, tlab.alloc_mark_word);
                }
                return (
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    self.inner.collector.current_alloc_mark_word(),
                );
            }
        }
        res
    }

    /// Cold JIT flat allocation slow path: flushes JIT TLAB state and active `ShadowFrame`
    /// chain, performs TLAB refill or Arena/External LOS allocation with full zeroing and
    /// safepoint/recovery handling, and returns `(href, new_cursor, new_limit, new_alloc_mark_word)`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage is exhausted.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold JIT slow-path syncs TLAB state and flat header parameters in one call"
    )]
    pub fn jit_alloc_flat_slow(
        &self,
        cursor: *mut u8,
        span_start: *mut u8,
        alloc_objects: usize,
        shadow_frame_top: *const ShadowFrame,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<(HeapRef, *mut u8, *mut u8, u64)> {
        self.inner
            .slot
            .shadow_frame_top
            .store(shadow_frame_top.cast_mut(), Ordering::Release);
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(tlab) = guard.as_mut() else {
            return Err(Error::OutOfMemory);
        };
        flush_pending_jit_tlab_into(tlab, &self.inner.slot);
        tlab.shadow_frame_top = shadow_frame_top;
        if cursor != span_start || alloc_objects != 0 {
            debug_assert_eq!(
                tlab.cursor, span_start,
                "jit_alloc_flat_slow span_start diverged from slot.tlab.cursor"
            );
            let delta = (cursor as usize).saturating_sub(span_start as usize);
            tlab.cursor = cursor;
            if delta != 0 {
                tlab.local_alloc_bytes = tlab.local_alloc_bytes.saturating_add(delta);
            }
            if alloc_objects != 0 {
                tlab.local_alloc_objects = tlab.local_alloc_objects.saturating_add(alloc_objects);
                tlab.local_hits = tlab
                    .local_hits
                    .saturating_add(u64::try_from(alloc_objects).unwrap_or(u64::MAX));
            }
        }
        self.inner.slot.tlab_epoch.fetch_add(1, Ordering::Release);
        let href = tlab.alloc_flat_zeroed(
            &self.inner.collector,
            &self.inner.slot,
            total_size,
            type_id,
            aux,
            extra_flags,
        )?;
        if (extra_flags & crate::header::IS_REFERENCE_BIT) != 0 {
            self.inner.collector.register_flat_reference(href.0);
        }
        Ok((href, tlab.cursor, tlab.limit, tlab.alloc_mark_word))
    }

    /// Lock-free LOS fast path for JIT large allocations (`total_size > MAX_IMMIX_OBJECT_SIZE`).
    ///
    /// Returns `Some(Ok((href, alloc_mark_word)))` without touching `slot.tlab` whenever heap
    /// headroom is available and no safepoint is pending. Returns `None` to fall back to
    /// [`Self::jit_alloc_flat_slow`] (which syncs TLAB state before `make_room` / safepoint poll).
    #[inline]
    #[must_use]
    pub fn jit_try_alloc_los_flat(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Option<Result<(HeapRef, u64)>> {
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        if aligned <= MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        if self.inner.slot.safepoint_flag.load(Ordering::Acquire) != 0 {
            return None;
        }
        let collector = &self.inner.collector;
        if collector.try_reserve_managed_bytes_once(aligned).is_err() {
            return None;
        }
        let born_cycle = collector.current_cycle_id();
        let tams_cycle = collector.current_tams_cycle_id();
        let Ok(allocation) = collector.arena().reserve_large_in_generation(
            aligned,
            HEADER_SIZE,
            aligned,
            born_cycle,
            tams_cycle,
            crate::arena::GEN_YOUNG,
        ) else {
            collector.release_managed_bytes(aligned);
            return None;
        };
        let header = allocation.header;
        let large_flags = allocation.header_flags();
        let mw = collector.current_alloc_mark_word();
        let mark_word = mw | large_flags | extra_flags;
        // SAFETY: `header` points to freshly allocated `aligned` bytes.
        unsafe {
            if !allocation.already_zeroed && aligned > HEADER_SIZE {
                std::ptr::write_bytes(
                    header.cast::<u8>().add(HEADER_SIZE),
                    0,
                    aligned - HEADER_SIZE,
                );
            }
            (*header).init(mark_word, type_id, aux);
        }
        allocation.publish();
        collector.record_object_allocated(1);
        self.inner
            .slot
            .total_allocated_bytes
            .fetch_add(aligned as u64, Ordering::Relaxed);
        let href = HeapRef(header);
        if (extra_flags & crate::header::IS_REFERENCE_BIT) != 0 {
            collector.register_flat_reference(href.0);
        }
        Some(Ok((href, mw)))
    }

    /// Fast 1-instruction check for a pending thread-local GC handshake.
    #[inline]
    #[must_use]
    pub fn safepoint_requested(&self) -> bool {
        self.inner.slot.safepoint_flag.load(Ordering::Relaxed) != 0
    }

    /// Acknowledges any pending thread-local GC handshake (scans roots, flushes SATB/counters,
    /// refreshes `alloc_mark_word`). Must NOT be called while holding locks that the registered
    /// `FrameRootScanner` acquires.
    #[inline]
    pub fn poll_safepoint_if_needed(&self) {
        if self.inner.slot.safepoint_flag.load(Ordering::Relaxed) != 0 {
            self.poll_safepoint_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn poll_safepoint_slow(&self) {
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tlab) = guard.as_mut() {
            flush_pending_jit_tlab_into(tlab, &self.inner.slot);
            tlab.poll_safepoint(&self.inner.collector, &self.inner.slot);
        }
    }

    /// Returns root occupancy statistics for this collector.
    #[must_use]
    pub fn root_statistics(&self) -> RootStatistics {
        self.inner.collector.root_statistics()
    }

    /// Flushes this context's local TLAB counters, retires its active block, and drains
    /// its local SATB buffer to the collector.
    pub fn flush(&self) {
        let mut guard = self
            .inner
            .slot
            .tlab
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tlab) = guard.as_mut() {
            flush_pending_jit_tlab_into(tlab, &self.inner.slot);
            tlab.retire_block_and_cache(&self.inner.collector, &self.inner.slot);
        }
        self.inner
            .slot
            .drain_satb(|ptr| self.inner.collector.enqueue_mark_root(ptr));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Configuration;

    #[test]
    fn lazy_jit_tlab_flush_defers_and_materializes_on_allocation() {
        let gc = GarbageCollector::with_config(Configuration::default());
        let ctx = ExecutionContext::new(gc);
        ctx.with(|| {
            // Prime a TLAB span via a fast-path allocation refill first.
            ctx.with_tlab(|tlab, slot| {
                tlab.refill(&ctx.inner.collector, slot, 64, true)
                    .expect("refill");
            });
            let (cursor, limit, _mw) = ctx.jit_tlab_sync_in();
            let epoch_before = ctx.jit_tlab_epoch();
            ctx.jit_publish_shadow_frame_top(std::ptr::null());

            // Operation that does not touch the TLAB skips flush completely.
            let (val, mutated) =
                ctx.with_lazy_jit_tlab_flush(cursor, cursor, 0, std::ptr::null(), || 42);
            assert_eq!(val, 42);
            assert!(!mutated);
            assert_eq!(ctx.jit_tlab_epoch(), epoch_before);

            // Simulate a 32-byte JIT bump without flushing; an operation that touches the TLAB
            // triggers `flush_pending_jit_tlab_into` automatically.
            let remaining = (limit as usize).saturating_sub(cursor as usize);
            if remaining >= 64 {
                // SAFETY: `remaining >= 64` keeps `bumped` strictly inside the active TLAB span.
                let bumped = unsafe { cursor.add(32) };
                let (no_touch, mutated_no_touch) =
                    ctx.with_lazy_jit_tlab_flush(bumped, cursor, 1, std::ptr::null(), || 7);
                assert_eq!(no_touch, 7);
                assert!(!mutated_no_touch);

                let (allocated, mutated_alloc) =
                    ctx.with_lazy_jit_tlab_flush(bumped, cursor, 1, std::ptr::null(), || {
                        ctx.with_tlab(|tlab, _| {
                            tlab.try_alloc_flat_fast_zeroed(
                                32,
                                crate::header::TYPE_ID_BYTE_ARRAY,
                                16,
                                0,
                            )
                            .is_some()
                        })
                    });
                assert!(allocated);
                assert!(mutated_alloc);
            }
        });
        ctx.flush();
    }

    #[test]
    fn nested_jit_tlab_sync_preserves_cursor_and_advances_epoch() {
        let gc = GarbageCollector::with_config(Configuration::default());
        let ctx = ExecutionContext::new(gc);
        ctx.with(|| {
            ctx.with_tlab(|tlab, slot| {
                tlab.refill(&ctx.inner.collector, slot, 256, true)
                    .expect("refill");
            });
            let (base_cursor, limit, _mw) = ctx.jit_tlab_sync_in();
            assert!((limit as usize).saturating_sub(base_cursor as usize) >= 256);

            // 1. Outer frame bumps 32 bytes lazily (`needs_flush == true`); nested `jit_tlab_sync_in`
            //    must flush the outer pending bump first so it never allocates over outer objects,
            //    and nested `jit_tlab_sync_out` must advance `tlab_epoch` and preserve both bumps.
            // SAFETY: remaining span >= 256 bytes.
            let outer_after = unsafe { base_cursor.add(32) };
            let epoch_before = ctx.jit_tlab_epoch();
            let (nested_after, mutated) =
                ctx.with_lazy_jit_tlab_flush(outer_after, base_cursor, 1, std::ptr::null(), || {
                    let (nested_cur, _lim, _mw) = ctx.jit_tlab_sync_in();
                    assert_eq!(
                        nested_cur, outer_after,
                        "nested jit_tlab_sync_in must flush outer pending bump"
                    );
                    // SAFETY: remaining span >= 224 bytes.
                    let inner_end = unsafe { nested_cur.add(32) };
                    ctx.jit_tlab_sync_out(inner_end, nested_cur, 1, std::ptr::null());
                    inner_end
                });
            assert!(mutated);
            assert_ne!(ctx.jit_tlab_epoch(), epoch_before);
            let (reloaded, _, _) = ctx.jit_tlab_sync_in();
            assert_eq!(reloaded, nested_after);

            // 2. Outer frame has zero pending bumps (`needs_flush == false`, matching direct-JNI
            //    fast paths); nested `jit_tlab_sync_out` must still advance `tlab_epoch` so the
            //    outer frame reloads the new cursor rather than reusing the stale one.
            let epoch_before_clean = ctx.jit_tlab_epoch();
            let (nested_after_clean, mutated_clean) =
                ctx.with_lazy_jit_tlab_flush(reloaded, reloaded, 0, std::ptr::null(), || {
                    let (nested_cur, _lim, _mw) = ctx.jit_tlab_sync_in();
                    assert_eq!(nested_cur, reloaded);
                    // SAFETY: remaining span >= 192 bytes.
                    let inner_end = unsafe { nested_cur.add(32) };
                    ctx.jit_tlab_sync_out(inner_end, nested_cur, 1, std::ptr::null());
                    inner_end
                });
            assert!(
                mutated_clean,
                "nested jit_tlab_sync_out must signal TLAB mutation via tlab_epoch"
            );
            assert_ne!(ctx.jit_tlab_epoch(), epoch_before_clean);
            let (reloaded2, _, _) = ctx.jit_tlab_sync_in();
            assert_eq!(reloaded2, nested_after_clean);

            // 3. Nested `jit_alloc_flat_slow` inside a clean `with_lazy_jit_tlab_flush` must
            //    also advance `tlab_epoch` and leave `slot.tlab.cursor` ahead of the allocation.
            let epoch_before_slow = ctx.jit_tlab_epoch();
            let (slow_cur, mutated_slow) =
                ctx.with_lazy_jit_tlab_flush(reloaded2, reloaded2, 0, std::ptr::null(), || {
                    let (nested_cur, _, _) = ctx.jit_tlab_sync_in();
                    let (_href, new_cur, _new_lim, _new_mw) = ctx
                        .jit_alloc_flat_slow(
                            nested_cur,
                            nested_cur,
                            0,
                            std::ptr::null(),
                            32,
                            crate::header::TYPE_ID_BYTE_ARRAY,
                            16,
                            0,
                        )
                        .expect("slow alloc");
                    new_cur
                });
            assert!(mutated_slow);
            assert_ne!(ctx.jit_tlab_epoch(), epoch_before_slow);
            let (reloaded3, _, _) = ctx.jit_tlab_sync_in();
            assert_eq!(reloaded3, slow_cur);

            // 4. `jit_tlab_sync_out` with zero local delta must never rewind `slot.tlab.cursor`.
            ctx.jit_tlab_sync_out(base_cursor, base_cursor, 0, std::ptr::null());
            let (reloaded4, _, _) = ctx.jit_tlab_sync_in();
            assert_eq!(reloaded4, slow_cur);
        });
        ctx.flush();
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn tlab_debug_fast_alloc_guards_safepoint_and_empty_snapshots() {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .max_heap_bytes(256 * 1024)
                .build(),
        );
        let ctx = ExecutionContext::new(gc.clone());
        assert!(format!("{:?}", ctx.inner).contains("ExecutionContextInner"));
        let _stats = ctx.root_statistics();

        // Empty TLAB snapshot before any refill returns null pointers.
        ctx.with(|| {
            ctx.with_tlab(|tlab, _| {
                assert!(format!("{tlab:?}").contains("Tlab"));
            });
            // Temporarily clear slot's TLAB to exercise `None` branches in jit_tlab_sync_in & snapshot.
            let taken = ctx
                .inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let (cur, lim, _mw) = ctx.jit_tlab_sync_in();
            assert!(cur.is_null() && lim.is_null());
            assert!(
                ctx.jit_alloc_flat_slow(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                    32,
                    crate::header::TYPE_ID_BYTE_ARRAY,
                    8,
                    0,
                )
                .is_err()
            );
            *ctx.inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = taken;

            // jit_try_alloc_los_flat with safepoint_flag != 0 returns None.
            let los_size = MAX_IMMIX_OBJECT_SIZE + 64;
            ctx.inner
                .slot
                .safepoint_flag
                .store(crate::handshake::SAFEPOINT_GC_BIT, Ordering::SeqCst);
            assert!(
                ctx.jit_try_alloc_los_flat(los_size, crate::header::TYPE_ID_BYTE_ARRAY, 8, 0)
                    .is_none()
            );
            ctx.poll_safepoint_slow();
            ctx.inner.slot.safepoint_flag.store(0, Ordering::SeqCst);

            // Refill TLAB, then test IS_REFERENCE_BIT LOS fast path and OOM fast path.
            ctx.with_tlab(|tlab, slot| {
                tlab.refill(&gc, slot, 64, true).expect("refill");
                assert!(tlab.alloc_fast(1024 * 1024).is_none());
            });
            let ref_tid = gc.types().register(crate::TypeDescriptor {
                kind: crate::FlatObjectKind::Instance,
                instance_size: u32::try_from(los_size).expect("u32"),
                ref_offsets: Box::new([]),
                reference_kind: Some(crate::ReferenceKind::Weak),
                referent_offset: 16,
                klass_token: 44,
                klass_owner: None,
            });
            let maybe_ref =
                ctx.jit_try_alloc_los_flat(los_size, ref_tid, 0, crate::header::IS_REFERENCE_BIT);
            assert!(maybe_ref.is_some());

            // Force try_reserve_managed_bytes_once failure -> None.
            assert!(
                ctx.jit_try_alloc_los_flat(
                    1024 * 1024,
                    crate::header::TYPE_ID_BYTE_ARRAY,
                    1024 * 1024,
                    0
                )
                .is_none()
            );

            // Push an SATB entry and flush to hit drain_satb in ExecutionContext::flush & detach.
            let (h, r) = gc
                .alloc_flat_zeroed_rooted(32, crate::header::TYPE_ID_BYTE_ARRAY, 8, 0)
                .expect("alloc");
            let _ = ctx.inner.slot.push_satb(h);
            ctx.flush();
            let _ = ctx.inner.slot.push_satb(h);
            gc.unroot_flat_header(r, h);
        });

        // Cross-collector `try_with_current_tlab` returns None when bound to a different collector.
        let other_gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());
        ctx.with(|| {
            assert!(try_with_current_tlab(&other_gc, |_, _| 1usize).is_none());
            // Contended lock returns None.
            let _hold = ctx
                .inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(try_with_current_tlab(&gc, |_, _| 1usize).is_none());
        });

        // Exercise flush_pending_jit_tlab_for_slot, begin_detach_raw/end_detach_raw with pending JIT TLAB,
        // detach_while, jit_poll_safepoint (with & without TLAB), and jit_alloc_flat_slow with delta > 0.
        ctx.with(|| {
            assert!(current_thread_slot().is_some());
            let prev_tls = clear_current_context_tls();
            assert!(current_thread_slot().is_none());
            assert!(with_current_tlab(&gc, |_, _| 1usize).is_none());
            restore_current_context_tls(prev_tls);

            assert!(with_current_tlab(&other_gc, |_, _| 1usize).is_none());
            ctx.with_tlab(|tlab, slot| {
                tlab.refill(&gc, slot, 64, true).expect("refill2");
            });
            let (cur, lim, _mw) = ctx.jit_tlab_sync_in();
            if (lim as usize).saturating_sub(cur as usize) >= 64 {
                // SAFETY: `cur + 32` is within active TLAB span.
                let bumped = unsafe { cur.add(32) };
                let ((), flushed_via_detach) =
                    ctx.with_lazy_jit_tlab_flush(bumped, cur, 1, std::ptr::null(), || {
                        assert!(has_pending_jit_tlab_for(&ctx.inner.slot));
                        ctx.detach_while(|| {
                            assert!(current_thread_slot().is_none());
                        });
                    });
                assert!(flushed_via_detach);
            }

            // flush_pending_jit_tlab_for_slot directly while pending JIT TLAB is active.
            let (cur2, lim2, _) = ctx.jit_tlab_sync_in();
            if (lim2 as usize).saturating_sub(cur2 as usize) >= 64 {
                // SAFETY: `cur2 + 16` is within active TLAB span.
                let bumped2 = unsafe { cur2.add(16) };
                let ((), flushed2) =
                    ctx.with_lazy_jit_tlab_flush(bumped2, cur2, 1, std::ptr::null(), || {
                        flush_pending_jit_tlab_for_slot(&ctx.inner.slot);
                    });
                assert!(flushed2);
            }

            // jit_poll_safepoint with delta > 0 & alloc_objects > 0, and with TLAB cleared.
            let (cur3, lim3, _) = ctx.jit_tlab_sync_in();
            if (lim3 as usize).saturating_sub(cur3 as usize) >= 32 {
                // SAFETY: `cur3 + 16` is within active TLAB span.
                let bumped3 = unsafe { cur3.add(16) };
                let _ = ctx.jit_poll_safepoint(bumped3, cur3, 1, std::ptr::null());
            }
            let taken = ctx
                .inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let (c_none, l_none, _) = ctx.jit_poll_safepoint(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            );
            assert!(c_none.is_null() && l_none.is_null());
            *ctx.inner
                .slot
                .tlab
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = taken;

            // jit_alloc_flat_slow with delta > 0 + IS_REFERENCE_BIT and jit_try_alloc_los_flat <= MAX_IMMIX_OBJECT_SIZE.
            assert!(
                ctx.jit_try_alloc_los_flat(64, crate::header::TYPE_ID_BYTE_ARRAY, 16, 0)
                    .is_none()
            );
            let (cur4, lim4, _) = ctx.jit_tlab_sync_in();
            if (lim4 as usize).saturating_sub(cur4 as usize) >= 32 {
                // SAFETY: `cur4 + 16` is within active TLAB span.
                let bumped4 = unsafe { cur4.add(16) };
                let res = ctx.jit_alloc_flat_slow(
                    bumped4,
                    cur4,
                    1,
                    std::ptr::null(),
                    32,
                    crate::header::TYPE_ID_BYTE_ARRAY,
                    8,
                    crate::header::IS_REFERENCE_BIT,
                );
                assert!(res.is_ok());
            }
            assert!(ctx.allocated_bytes() > 0);
            let _ = ctx.root_statistics();
            assert!(!ctx.safepoint_requested());
            ctx.poll_safepoint_if_needed();
        });
    }

    #[test]
    fn tight_bounded_heap_recycles_small_holes_without_premature_oom() {
        use crate::config::ConfigurationBuilder;

        // 2 MiB logical cap (8 MiB / 128-block reserved arena on Unix-64). Fill every arena block
        // with 256 B (1-line) objects in waves, rooting every 7th object (~1.12 MiB live < 2 MiB)
        // so all 128 blocks stay committed with <= 6-line (1536 B < 2048 B) holes and 0 empty blocks.
        let config = ConfigurationBuilder::new()
            .max_heap_bytes(2 * 1024 * 1024)
            .allocation_threshold(usize::MAX)
            .threads(1)
            .build();
        let gc = GarbageCollector::with_config(config);
        let ctx = ExecutionContext::new(gc.clone());
        let mut pinned_roots = Vec::new();
        let mut index = 0usize;
        let mut exhausted = false;

        for _wave in 0..16 {
            ctx.with(|| {
                for _ in 0..4096 {
                    let res = ctx.with_tlab(|tlab, slot| {
                        tlab.alloc_flat_zeroed(
                            &gc,
                            slot,
                            LINE_SIZE,
                            crate::header::TYPE_ID_BYTE_ARRAY,
                            u32::try_from(LINE_SIZE - HEADER_SIZE).unwrap_or(0),
                            0,
                        )
                    });
                    let Ok(href) = res else {
                        break;
                    };
                    if index.is_multiple_of(7) {
                        pinned_roots.push((href, gc.root_flat_header(href.0)));
                    }
                    index += 1;
                }
                ctx.with_tlab(|tlab, slot| tlab.retire_block_and_cache(&gc, slot));
            });
            gc.collect_full().expect("collect_full");
            if let Ok(blk) = gc.arena().acquire_empty_block(0) {
                gc.arena().reclaim_empty_blocks(&[blk], false);
            } else {
                exhausted = true;
                break;
            }
        }
        assert_ne!(pinned_roots.len(), 0);
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        assert!(
            exhausted,
            "expected waves to exhaust all empty arena blocks"
        );
        let _ = exhausted;

        // Every block has <= 1536 B holes: preferred (>= 2048 B) probe returns None without
        // evicting small-hole blocks, while `recyclable_young_blocks()` keeps them available.
        assert!(gc.arena().recyclable_young_blocks() > 0);
        assert!(
            gc.arena()
                .acquire_recyclable_block_for_size(MIN_PREFERRED_HOLE_BYTES, 0)
                .is_none()
        );
        assert!(gc.arena().recyclable_young_blocks() > 0);

        // Small allocations MUST succeed via the tight-heap small-hole fallback (both `refill`
        // and `refill_no_recovery`) instead of throwing premature OOM.
        ctx.with(|| {
            for _ in 0..512 {
                let res = ctx.with_tlab(|tlab, slot| {
                    tlab.alloc_flat_zeroed(&gc, slot, 64, crate::header::TYPE_ID_BYTE_ARRAY, 48, 0)
                });
                assert!(
                    res.is_ok(),
                    "tight bounded heap with free holes must not OOM"
                );
            }
            ctx.with_tlab(|tlab, slot| {
                tlab.refill_no_recovery(&gc, slot, 64)
                    .expect("refill_no_recovery should reuse remaining small holes before OOM");
            });
        });

        for (href, slot) in pinned_roots {
            gc.unroot_flat_header(slot, href.0);
        }
    }
}
