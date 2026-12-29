use super::{Arena, CARD_CLEAN, GEN_YOUNG};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use super::{
    BLOCK_HEADER_SIZE, BLOCK_SIZE, BLOCK_STATE_FREE, BLOCK_STATE_LARGE, BLOCK_STATE_LARGE_CONT,
    BlockHeader, CARD_SIZE, CARDS_PER_BLOCK, ContiguousState, GEN_OLD, USABLE_BLOCK_BYTES,
    coalesce_free_span,
};
use crate::error::{Error, Result};
use crate::header::{EXTERNAL_LOS_BIT, HEADER_SIZE, LOS_BIT, ObjectHeader, align_granule};
use portable_atomic::AtomicU64;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::sync::atomic::{AtomicU8, Ordering};

/// First card index covering usable object payload (`1536 / 512 == 3`).
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
const FIRST_PAYLOAD_CARD: usize = BLOCK_HEADER_SIZE / CARD_SIZE;
/// Top bit of `BlockHeader::dirty_payload_end` recording that a 1-block LOS span had
/// 100% zero payload and 100% `CARD_CLEAN` cards at allocation time (enabling sound
/// card-tracked selective re-zeroing for dead `GEN_YOUNG` reference arrays).
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
const DIRTY_WAS_FULLY_ZEROED: u32 = 1 << 31;

/// An external Large Object Space entry allocated via `std::alloc` (used on Wasm32,
/// Miri, Windows, or if a huge object exceeds remaining contiguous arena space).
#[derive(Debug)]
pub(crate) struct ExternalLosEntry {
    pub header: *mut ObjectHeader,
    pub layout: Layout,
    pub charged_bytes: usize,
    pub payload_offset: usize,
    pub generation: u8,
    pub age: u8,
    pub born_cycle_id: u64,
    pub tams_cycle_id: u64,
    pub marked_cycle_id: AtomicU64,
    pub dirty_card: AtomicU8,
}

// SAFETY: heap-owned raw pointer synchronized by collector lock/sweep.
unsafe impl Send for ExternalLosEntry {}
// SAFETY: guarded by `Mutex` in `Arena`.
unsafe impl Sync for ExternalLosEntry {}

/// A reserved Large Object Space allocation whose header and payload are initialized before
/// [`LargeAllocation::publish`] makes it visible to concurrent lookup and GC recovery paths.
pub(crate) struct LargeAllocation<'a> {
    arena: &'a Arena,
    pub(crate) header: *mut ObjectHeader,
    pub(crate) already_zeroed: bool,
    external: Option<ExternalLosEntry>,
}

impl LargeAllocation<'_> {
    /// Returns `true` if this allocation is backed by External LOS (`std::alloc`).
    #[inline]
    #[must_use]
    pub(crate) const fn is_external(&self) -> bool {
        self.external.is_some()
    }

    /// Returns the `ObjectHeader::mark_word` LOS flags for this allocation.
    #[inline]
    #[must_use]
    pub(crate) const fn header_flags(&self) -> u64 {
        if self.is_external() {
            LOS_BIT | EXTERNAL_LOS_BIT
        } else {
            LOS_BIT
        }
    }

    /// Publishes this fully initialized Large Object so concurrent header validation can observe it.
    pub(crate) fn publish(self) {
        if let Some(entry) = self.external {
            self.arena
                .external_los
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(entry);
        } else {
            #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
            {
                // SAFETY: only a contiguous LOS head can be reserved without an external entry.
                let block = unsafe { &*BlockHeader::from_interior_ptr(self.header.cast()) };
                block.object_count.store(1, Ordering::Release);
            }
        }
    }
}

/// Active Large Object Space span living inside the contiguous `mmap` arena.
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ArenaLosSpan {
    pub start_block: usize,
    pub span_blocks: usize,
    pub charged_bytes: usize,
    pub born_cycle_id: u64,
}

/// Summary returned by [`Arena::sweep_arena_los_spans`].
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
pub(crate) struct ArenaLosSweepResult {
    pub swept_objects: usize,
    pub swept_bytes: usize,
    pub promoted_objects: usize,
    pub promoted_bytes: usize,
    pub old_prev_bytes: usize,
    pub old_dead_bytes: usize,
    pub deferred_destroy: Vec<(ArenaLosSpan, *mut ObjectHeader)>,
}

impl Arena {
    /// Allocates a Large Object (`total_size > MAX_IMMIX_OBJECT_SIZE` or over-aligned).
    ///
    /// On 64-bit Unix, fits the object into a coalesced multi-block span inside the
    /// contiguous `mmap` arena (zero syscalls!) whenever `align <= 16` and space permits,
    /// falling back to external `std::alloc` otherwise.
    ///
    /// Returns `(header_ptr, is_external_los, already_zeroed)`. Callers must synchronize
    /// initialization with concurrent collection and raw-address lookups.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] on allocation failure.
    pub fn allocate_large(
        &self,
        total_size: usize,
        align: usize,
        charged_bytes: usize,
        born_cycle_id: u64,
        tams_cycle_id: u64,
    ) -> Result<(*mut ObjectHeader, bool, bool)> {
        let allocation = self.reserve_large_in_generation(
            total_size,
            align,
            charged_bytes,
            born_cycle_id,
            tams_cycle_id,
            GEN_YOUNG,
        )?;
        let result = (
            allocation.header,
            allocation.is_external(),
            allocation.already_zeroed,
        );
        allocation.publish();
        Ok(result)
    }

    /// Reserves a Large Object directly in the specified `generation` (`GEN_YOUNG` or `GEN_OLD`).
    ///
    /// Used by leaf pretenuring so both contiguous Arena LOS spans (64-bit Unix) and external
    /// `std::alloc` LOS entries (Windows, Wasm32, Miri, and huge fallback) are published with
    /// their target generation atomically before becoming visible to GC sweep/verification.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] on allocation failure.
    pub(crate) fn reserve_large_in_generation(
        &self,
        total_size: usize,
        align: usize,
        charged_bytes: usize,
        born_cycle_id: u64,
        tams_cycle_id: u64,
        generation: u8,
    ) -> Result<LargeAllocation<'_>> {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        if align <= HEADER_SIZE {
            let aligned_obj = align_granule(total_size);
            let Some(needed_bytes) = BLOCK_HEADER_SIZE.checked_add(aligned_obj) else {
                return Err(Error::OutOfMemory);
            };
            let span_blocks = needed_bytes.div_ceil(BLOCK_SIZE);
            if let Some((header, already_zeroed)) = self.try_alloc_arena_span(
                span_blocks,
                aligned_obj,
                charged_bytes,
                born_cycle_id,
                tams_cycle_id,
                generation,
            ) {
                return Ok(LargeAllocation {
                    arena: self,
                    header,
                    already_zeroed,
                    external: None,
                });
            }
        }
        // External LOS path (Wasm32, Miri, Windows, over-aligned Rust types, or huge fallback).
        let eff_align = align.max(HEADER_SIZE);
        // Place ObjectHeader immediately preceding the aligned payload.
        let payload_offset = HEADER_SIZE.max(eff_align);
        let payload_size = total_size.saturating_sub(HEADER_SIZE);
        let Some(alloc_bytes) =
            payload_offset.checked_add(align_granule(payload_size.max(HEADER_SIZE)))
        else {
            return Err(Error::OutOfMemory);
        };
        let layout =
            Layout::from_size_align(alloc_bytes, eff_align).map_err(|_| Error::OutOfMemory)?;
        // SAFETY: non-zero aligned layout.
        let raw = unsafe { alloc_zeroed(layout) };
        if raw.is_null() {
            return Err(Error::OutOfMemory);
        }
        // Place header at `raw + payload_offset - HEADER_SIZE` so `header + HEADER_SIZE` is `eff_align`-aligned!
        // SAFETY: `payload_offset >= HEADER_SIZE` and `< alloc_bytes`.
        let header = unsafe { raw.add(payload_offset - HEADER_SIZE).cast::<ObjectHeader>() };
        let entry = ExternalLosEntry {
            header,
            layout,
            charged_bytes,
            payload_offset,
            generation,
            age: 0,
            born_cycle_id,
            tams_cycle_id,
            marked_cycle_id: AtomicU64::new(0),
            dirty_card: AtomicU8::new(CARD_CLEAN),
        };
        Ok(LargeAllocation {
            arena: self,
            header,
            already_zeroed: true,
            external: Some(entry),
        })
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[expect(
        clippy::too_many_lines,
        reason = "span allocation and block header setup"
    )]
    fn try_alloc_arena_span(
        &self,
        span_blocks: usize,
        aligned_obj_bytes: usize,
        charged_bytes: usize,
        born_cycle_id: u64,
        tams_cycle_id: u64,
        generation: u8,
    ) -> Option<(*mut ObjectHeader, bool)> {
        let mut state = self
            .contiguous
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut already_zeroed = false;
        let start = if span_blocks == 1
            && let Some(idx) = state.free_singles_zeroed.pop()
        {
            already_zeroed = true;
            idx
        } else if span_blocks == 1
            && let Some(idx) = state.free_singles.pop()
        {
            idx
        } else {
            // Find first coalesced free span >= span_blocks.
            let found = state
                .free_spans
                .iter()
                .find_map(|(&s, &len)| (len >= span_blocks).then_some((s, len)));
            let (s, len) = if let Some(pair) = found {
                pair
            } else {
                // Coalesce cached single blocks (both dirty and zeroed) back into free_spans and retry!
                let singles = std::mem::take(&mut state.free_singles);
                let had_singles = !singles.is_empty();
                for idx in singles {
                    coalesce_free_span(&mut state.free_spans, idx, 1);
                }
                let zeroed = std::mem::take(&mut state.free_singles_zeroed);
                let had_zeroed = !zeroed.is_empty();
                for idx in zeroed {
                    coalesce_free_span(&mut state.free_spans, idx, 1);
                }
                if had_singles || had_zeroed {
                    state.free_spans_dirty = true;
                }
                state
                    .free_spans
                    .iter()
                    .find_map(|(&s, &len)| (len >= span_blocks).then_some((s, len)))?
            };
            state.free_spans.remove(&s);
            if len > span_blocks {
                state.free_spans.insert(s + span_blocks, len - span_blocks);
            }
            if span_blocks == 1 && s >= state.initialized_blocks {
                // Brand-new kernel-zeroed mmap page!
                already_zeroed = true;
            }
            s
        };

        let prev_initialized = state.initialized_blocks;
        let end = start + span_blocks;
        if end > prev_initialized {
            for idx in prev_initialized..end {
                // SAFETY: `idx < state.num_blocks`.
                let p = unsafe {
                    state
                        .base
                        .as_ptr()
                        .add(idx * BLOCK_SIZE)
                        .cast::<BlockHeader>()
                };
                let st = match idx.cmp(&start) {
                    std::cmp::Ordering::Equal => BLOCK_STATE_LARGE,
                    std::cmp::Ordering::Greater => BLOCK_STATE_LARGE_CONT,
                    std::cmp::Ordering::Less => BLOCK_STATE_FREE,
                };
                // SAFETY: newly initialized block header.
                unsafe {
                    (&mut *p).init(
                        u32::try_from(idx).unwrap_or(u32::MAX),
                        if idx == start {
                            u32::try_from(span_blocks).unwrap_or(u32::MAX)
                        } else {
                            0
                        },
                        st,
                    );
                }
            }
            state.initialized_blocks = end;
            self.initialized_blocks
                .store(state.initialized_blocks, Ordering::Release);
        }
        // Reset start block header & release any lazy DropList on previously initialized
        // continuation blocks before the LOS payload overwrites their bytes.
        // SAFETY: `start < state.num_blocks`.
        let head_ptr = unsafe {
            state
                .base
                .as_ptr()
                .add(start * BLOCK_SIZE)
                .cast::<BlockHeader>()
        };
        let dirty_end =
            u32::try_from(aligned_obj_bytes.min(USABLE_BLOCK_BYTES)).unwrap_or(u32::MAX);
        // SAFETY: exclusive ownership of span under mutex; restore `block_index` in case
        // `madvise(MADV_DONTNEED)` zeroed page 0 while this span was free.
        unsafe {
            (&mut *head_ptr).block_index = u32::try_from(start).unwrap_or(u32::MAX);
            (&mut *head_ptr).span_blocks = u32::try_from(span_blocks).unwrap_or(u32::MAX);
            (&*head_ptr).reset_for_los_reuse(BLOCK_STATE_LARGE);
            if generation == GEN_OLD {
                (&*head_ptr).generation.store(GEN_OLD, Ordering::Release);
            }
            // Store `born_cycle_id` in `sweep_cycle_id` (unused by LOS) for O(1) liveness queries,
            // and post-RootScan `tams_cycle_id` for sound G1-TAMS mark/SATB skipping.
            (&*head_ptr)
                .sweep_cycle_id
                .store(born_cycle_id, Ordering::Release);
            (&*head_ptr)
                .tams_cycle_id
                .store(tams_cycle_id, Ordering::Release);
            if already_zeroed && span_blocks == 1 {
                (&*head_ptr)
                    .dirty_payload_end
                    .store(dirty_end | DIRTY_WAS_FULLY_ZEROED, Ordering::Relaxed);
            } else {
                let prev_dirty = (&*head_ptr).dirty_payload_end.load(Ordering::Relaxed)
                    & !DIRTY_WAS_FULLY_ZEROED;
                (&*head_ptr)
                    .dirty_payload_end
                    .store(prev_dirty.max(dirty_end), Ordering::Relaxed);
            }
            (&*head_ptr)
                .charged_bytes
                .store(charged_bytes, Ordering::Relaxed);
            (&*head_ptr).object_count.store(0, Ordering::Relaxed);
        }
        for idx in (start + 1)..end {
            // SAFETY: `idx < state.num_blocks`.
            let cont_ptr = unsafe {
                state
                    .base
                    .as_ptr()
                    .add(idx * BLOCK_SIZE)
                    .cast::<BlockHeader>()
            };
            if idx < prev_initialized {
                // SAFETY: previously free Immix block whose DropList must be freed before
                // the contiguous LOS payload overwrites offset 0 of this block.
                unsafe {
                    (&*cont_ptr).free_drop_list();
                }
            }
            // SAFETY: continuation block exclusively owned.
            unsafe {
                (&*cont_ptr)
                    .state
                    .store(BLOCK_STATE_LARGE_CONT, Ordering::Release);
            }
        }
        // Blocks from `free_singles_zeroed` and fresh mmap pages already have all cards `CARD_CLEAN`.
        if !(already_zeroed && span_blocks == 1) {
            let first_card = start * CARDS_PER_BLOCK;
            let card_count = span_blocks * CARDS_PER_BLOCK;
            if first_card + card_count <= state.card_table.len() {
                // SAFETY: exclusive ownership of free span's card slice under `&mut state`.
                unsafe {
                    std::ptr::write_bytes(
                        state.card_table.as_mut_ptr().add(first_card).cast::<u8>(),
                        CARD_CLEAN,
                        card_count,
                    );
                }
            }
        }
        state.active_los_spans.push(ArenaLosSpan {
            start_block: start,
            span_blocks,
            charged_bytes,
            born_cycle_id,
        });
        self.committed_blocks
            .fetch_add(span_blocks, Ordering::Relaxed);
        // Invariant: `head_ptr` + `BLOCK_HEADER_SIZE` is 16-byte aligned and inside our span.
        Some((
            BlockHeader::payload_start(head_ptr).cast::<ObjectHeader>(),
            already_zeroed,
        ))
    }

    /// Snapshots all active arena LOS spans (64-bit Unix only).
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    pub(crate) fn snapshot_arena_los_spans(&self) -> Vec<(ArenaLosSpan, *mut ObjectHeader)> {
        let state = self
            .contiguous
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .active_los_spans
            .iter()
            .map(|&span| {
                // SAFETY: `span.start_block < state.num_blocks`.
                let blk = unsafe {
                    state
                        .base
                        .as_ptr()
                        .add(span.start_block * BLOCK_SIZE)
                        .cast::<BlockHeader>()
                };
                (span, BlockHeader::payload_start(blk).cast::<ObjectHeader>())
            })
            .collect()
    }

    /// Reclaims a single dead arena LOS span inside an already-locked `ContiguousState`.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    fn reclaim_one_los_span_locked(
        &self,
        state: &mut ContiguousState,
        span: ArenaLosSpan,
        max_cached_singles: usize,
        do_decommit: bool,
        to_decommit: &mut Vec<(usize, usize)>,
    ) {
        self.clear_span_cards(span.start_block, span.span_blocks);
        // SAFETY: span is dead and owned exclusively by sweep.
        let head = unsafe {
            state
                .base
                .as_ptr()
                .add(span.start_block * BLOCK_SIZE)
                .cast::<BlockHeader>()
        };
        // SAFETY: exclusively owned dead block header (never touched Immix bitmaps).
        unsafe {
            (&*head).reset_for_los_reuse(BLOCK_STATE_FREE);
        }
        for idx in (span.start_block + 1)..(span.start_block + span.span_blocks) {
            // SAFETY: continuation block within arena; payload overwrote header bytes, so re-init.
            let cont = unsafe {
                state
                    .base
                    .as_ptr()
                    .add(idx * BLOCK_SIZE)
                    .cast::<BlockHeader>()
            };
            // SAFETY: exclusively owned dead continuation block with no active DropList.
            // Mark payload dirty because the dead multi-block LOS payload overwrote it.
            unsafe {
                (&mut *cont).init(u32::try_from(idx).unwrap_or(u32::MAX), 1, BLOCK_STATE_FREE);
                (&*cont).dirty_payload_end.store(
                    u32::try_from(USABLE_BLOCK_BYTES).unwrap_or(u32::MAX),
                    Ordering::Relaxed,
                );
            }
        }
        if span.span_blocks == 1 && state.free_singles.len() < max_cached_singles && !do_decommit {
            state.free_singles.push(span.start_block);
        } else if do_decommit || self.should_decommit_excess(state.initialized_blocks) {
            to_decommit.push((span.start_block, span.span_blocks));
        } else {
            state.free_spans_dirty = true;
            coalesce_free_span(&mut state.free_spans, span.start_block, span.span_blocks);
        }
    }

    /// Zeroes a reclaimed 1-block LOS span outside `arena.contiguous` lock and resets all 128
    /// cards in `card_table` to `CARD_CLEAN` so `free_singles_zeroed` preserves both invariants.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    unsafe fn prezero_reclaimed_los_block(
        &self,
        block_idx: usize,
        blk: *mut BlockHeader,
        dirty_len: usize,
        selective: bool,
    ) {
        let first_card = block_idx * CARDS_PER_BLOCK;
        let has_cards = first_card + CARDS_PER_BLOCK <= self.card_table_len;
        if selective && has_cards {
            // Always zero the 16-byte `ObjectHeader` (written without dirtying a card).
            // SAFETY: caller exclusively owns `blk`.
            unsafe {
                std::ptr::write_bytes(BlockHeader::payload_start(blk), 0, HEADER_SIZE);
            }
            for c in 0..FIRST_PAYLOAD_CARD {
                // SAFETY: `first_card + c < self.card_table_len`.
                let slot = unsafe { &*self.card_table_ptr.add(first_card + c) };
                if slot.load(Ordering::Relaxed) != CARD_CLEAN {
                    slot.store(CARD_CLEAN, Ordering::Relaxed);
                }
            }
            let blk_u8 = blk.cast::<u8>();
            // SAFETY: `first_card + FIRST_PAYLOAD_CARD .. first_card + CARDS_PER_BLOCK` lies in `card_table_ptr`.
            let payload_cards = unsafe { self.card_table_ptr.add(first_card + FIRST_PAYLOAD_CARD) };
            let payload_card_count = CARDS_PER_BLOCK - FIRST_PAYLOAD_CARD;
            // SAFETY: exclusively owned dead block; SIMD skips clean runs and zeroes only dirty 512 B cards.
            unsafe {
                crate::simd::visit_dirty_cards(
                    payload_cards,
                    payload_card_count,
                    CARD_CLEAN,
                    |rel| {
                        let card_in_blk = FIRST_PAYLOAD_CARD + rel;
                        std::ptr::write_bytes(blk_u8.add(card_in_blk * CARD_SIZE), 0, CARD_SIZE);
                        (&*payload_cards.add(rel)).store(CARD_CLEAN, Ordering::Relaxed);
                    },
                );
            }
        } else {
            if dirty_len > 0 {
                // SAFETY: caller exclusively owns `blk`.
                unsafe {
                    std::ptr::write_bytes(BlockHeader::payload_start(blk), 0, dirty_len);
                }
            }
            if has_cards {
                for c in 0..CARDS_PER_BLOCK {
                    // SAFETY: `first_card + c < self.card_table_len`.
                    let slot = unsafe { &*self.card_table_ptr.add(first_card + c) };
                    if slot.load(Ordering::Relaxed) != CARD_CLEAN {
                        slot.store(CARD_CLEAN, Ordering::Relaxed);
                    }
                }
            }
        }
        // SAFETY: caller exclusively owns `blk`.
        unsafe {
            (&*blk).dirty_payload_end.store(0, Ordering::Release);
        }
    }

    /// Single-pass O(N) in-place sweep of Arena LOS spans (Native Unix).
    ///
    /// Dead spans whose objects have neither `Drop` nor handle registration (100% of Java arrays!)
    /// are reclaimed immediately into `free_singles` / `free_spans` with zero allocations or sorts.
    /// Any dead spans requiring `destroy_dead_header` are returned so the caller destroys them
    /// outside the arena lock and passes them to [`Self::reclaim_deferred_los_spans`].
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[expect(
        clippy::too_many_lines,
        reason = "in-place LOS sweep with lock-free concurrent pre-zeroing kept together"
    )]
    pub(crate) fn sweep_arena_los_spans(
        &self,
        is_full: bool,
        cur_cycle: u64,
        promotion_age: usize,
        types: &crate::header::TypeTable,
    ) -> ArenaLosSweepResult {
        let mut state = self
            .contiguous
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let max_cached_singles = self.max_cached_singles();
        let do_decommit = is_full && self.should_decommit_excess(state.initialized_blocks);

        let mut swept_objs = 0usize;
        let mut swept_bytes = 0usize;
        let mut promoted = 0usize;
        let mut promoted_bytes = 0usize;
        let mut old_prev_bytes = 0usize;
        let mut old_dead_bytes = 0usize;
        let mut reclaimed_blocks = 0usize;
        let mut deferred_destroy: Vec<(ArenaLosSpan, *mut ObjectHeader)> = Vec::new();
        let mut to_prezero: Vec<(usize, *mut BlockHeader, usize, bool)> = Vec::new();
        let mut to_decommit: Vec<(usize, usize)> = Vec::new();
        let base = state.base;
        let init_blocks = state.initialized_blocks;

        let mut idx = 0usize;
        while idx < state.active_los_spans.len() {
            let Some(&span) = state.active_los_spans.get(idx) else {
                break;
            };
            if span.born_cycle_id >= cur_cycle {
                idx += 1;
                continue;
            }
            // SAFETY: `span.start_block < state.num_blocks`.
            let blk = unsafe {
                state
                    .base
                    .as_ptr()
                    .add(span.start_block * BLOCK_SIZE)
                    .cast::<BlockHeader>()
            };
            // SAFETY: `blk` is the live head block of `span`.
            let blk_ref = unsafe { &*blk };
            let generation = blk_ref.generation.load(Ordering::Acquire);
            if !is_full && generation == GEN_OLD {
                idx += 1;
                continue;
            }
            if is_full && generation == GEN_OLD {
                old_prev_bytes = old_prev_bytes.saturating_add(span.charged_bytes);
            }
            let marked = blk_ref.los_marked_cycle_id.load(Ordering::Acquire) == cur_cycle;
            if marked {
                // Clear stale birth/TAMS cycle stamps once the span has survived past birth.
                if span.born_cycle_id != 0 && span.born_cycle_id < cur_cycle {
                    if let Some(slot) = state.active_los_spans.get_mut(idx) {
                        slot.born_cycle_id = 0;
                    }
                    blk_ref.sweep_cycle_id.store(0, Ordering::Relaxed);
                }
                if blk_ref.tams_cycle_id.load(Ordering::Relaxed) < cur_cycle {
                    blk_ref.tams_cycle_id.store(0, Ordering::Relaxed);
                }
                if generation == GEN_YOUNG {
                    let next_age = blk_ref
                        .age
                        .fetch_add(1, Ordering::Relaxed)
                        .saturating_add(1);
                    if usize::from(next_age) >= promotion_age {
                        let obj_hdr = BlockHeader::payload_start(blk).cast::<ObjectHeader>();
                        // SAFETY: `obj_hdr` is live.
                        unsafe {
                            let h = &*obj_hdr;
                            h.set_old();
                            if !h.is_rust_gc()
                                && let Some(entry) = types.get_compiled(h.type_id)
                            {
                                entry.record_promotion();
                            }
                            if blk_ref.has_ref_objects.load(Ordering::Acquire) {
                                self.mark_span_cards_dirty(blk, span.span_blocks);
                            }
                        }
                        blk_ref.generation.store(GEN_OLD, Ordering::Release);
                        promoted += 1;
                        promoted_bytes = promoted_bytes.saturating_add(span.charged_bytes);
                    }
                }
                idx += 1;
            } else {
                let removed = state.active_los_spans.swap_remove(idx);
                let obj_hdr = BlockHeader::payload_start(blk).cast::<ObjectHeader>();
                swept_objs += 1;
                swept_bytes = swept_bytes.saturating_add(removed.charged_bytes);
                if is_full && generation == GEN_OLD {
                    old_dead_bytes = old_dead_bytes.saturating_add(removed.charged_bytes);
                }
                // SAFETY: `obj_hdr` is unreachable and exclusively owned by sweep.
                let (needs_destroy, is_ref_array) = unsafe {
                    let h = &*obj_hdr;
                    let destroy = h.has_drop() || h.has_handle_registration();
                    let ref_arr = !destroy
                        && !h.is_rust_gc()
                        && types.get(h.type_id).is_some_and(|d| {
                            matches!(d.kind, crate::header::FlatObjectKind::ReferenceArray)
                        });
                    (destroy, ref_arr)
                };
                if needs_destroy {
                    deferred_destroy.push((removed, obj_hdr));
                } else if removed.span_blocks == 1
                    && !do_decommit
                    && state.free_singles_zeroed.len() + to_prezero.len() < max_cached_singles
                {
                    let raw_dirty = blk_ref.dirty_payload_end.load(Ordering::Relaxed);
                    let was_fully_zeroed = (raw_dirty & DIRTY_WAS_FULLY_ZEROED) != 0;
                    let dirty_len =
                        ((raw_dirty & !DIRTY_WAS_FULLY_ZEROED) as usize).min(USABLE_BLOCK_BYTES);
                    let selective = generation == GEN_YOUNG && was_fully_zeroed && is_ref_array;
                    blk_ref.reset_for_los_reuse(BLOCK_STATE_FREE);
                    to_prezero.push((removed.start_block, blk, dirty_len, selective));
                } else {
                    reclaimed_blocks += removed.span_blocks;
                    self.reclaim_one_los_span_locked(
                        &mut state,
                        removed,
                        max_cached_singles,
                        do_decommit,
                        &mut to_decommit,
                    );
                }
            }
        }
        drop(state);

        if !to_decommit.is_empty() {
            for &(start, len) in &to_decommit {
                Self::decommit_span_payloads(base, start, len, init_blocks);
            }
            let mut state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (start, len) in to_decommit {
                coalesce_free_span(&mut state.free_spans, start, len);
            }
        }

        if reclaimed_blocks > 0 {
            self.committed_blocks
                .fetch_sub(reclaimed_blocks, Ordering::Relaxed);
        }

        // Concurrent pre-zeroing in 32-block L3-hot chunks OUTSIDE `arena.contiguous` lock!
        // Dead `GEN_YOUNG` 1-block reference arrays that started fully zeroed + clean-carded
        // use card-tracked selective re-zeroing (every non-null store dirtied its 512B card,
        // and `GEN_YOUNG` cards are never cleared during the object's lifetime).
        if !to_prezero.is_empty() {
            std::sync::atomic::fence(Ordering::Acquire);
            for chunk in to_prezero.chunks(32) {
                for &(block_idx, blk, dirty_len, selective) in chunk {
                    // SAFETY: `blk` was removed from `active_los_spans` and is exclusively owned.
                    unsafe {
                        self.prezero_reclaimed_los_block(block_idx, blk, dirty_len, selective);
                    }
                }
                let mut overflow_decommit = Vec::new();
                let (chunk_base, chunk_init) = {
                    let mut state = self
                        .contiguous
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let above_keep = self.should_decommit_excess(state.initialized_blocks);
                    for &(block_idx, _, _, _) in chunk {
                        if state.free_singles_zeroed.len() < max_cached_singles {
                            state.free_singles_zeroed.push(block_idx);
                        } else if above_keep {
                            overflow_decommit.push(block_idx);
                        } else {
                            state.free_spans_dirty = true;
                            coalesce_free_span(&mut state.free_spans, block_idx, 1);
                        }
                    }
                    (state.base, state.initialized_blocks)
                };
                if !overflow_decommit.is_empty() {
                    let runs = Self::coalesce_index_runs(&mut overflow_decommit);
                    for &(start, len) in &runs {
                        Self::decommit_span_payloads(chunk_base, start, len, chunk_init);
                    }
                    let mut state = self
                        .contiguous
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (start, len) in runs {
                        coalesce_free_span(&mut state.free_spans, start, len);
                    }
                }
                self.committed_blocks
                    .fetch_sub(chunk.len(), Ordering::Relaxed);
            }
        }
        ArenaLosSweepResult {
            swept_objects: swept_objs,
            swept_bytes,
            promoted_objects: promoted,
            promoted_bytes,
            old_prev_bytes,
            old_dead_bytes,
            deferred_destroy,
        }
    }

    /// Reclaims deferred dead arena LOS spans after their headers were destroyed outside the lock.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    pub(crate) fn reclaim_deferred_los_spans(
        &self,
        deferred: &[(ArenaLosSpan, *mut ObjectHeader)],
        is_full: bool,
    ) {
        if deferred.is_empty() {
            return;
        }
        let mut to_decommit = Vec::new();
        let (base, init_blocks, total_blocks) = {
            let mut state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let max_cached_singles = self.max_cached_singles();
            let do_decommit = is_full && self.should_decommit_excess(state.initialized_blocks);
            let mut total_blocks = 0usize;
            for &(span, _) in deferred {
                total_blocks += span.span_blocks;
                self.reclaim_one_los_span_locked(
                    &mut state,
                    span,
                    max_cached_singles,
                    do_decommit,
                    &mut to_decommit,
                );
            }
            (state.base, state.initialized_blocks, total_blocks)
        };
        if !to_decommit.is_empty() {
            for &(start, len) in &to_decommit {
                Self::decommit_span_payloads(base, start, len, init_blocks);
            }
            let mut state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (start, len) in to_decommit {
                coalesce_free_span(&mut state.free_spans, start, len);
            }
        }
        self.committed_blocks
            .fetch_sub(total_blocks, Ordering::Relaxed);
    }

    /// Atomically marks an external LOS entry with `cycle_id`, returning `true` if newly marked
    /// (and `false` for G1-TAMS newborn entries born during or after `cycle_id`).
    pub(crate) fn try_mark_external_los(&self, header: *mut ObjectHeader, cycle_id: u64) -> bool {
        let los = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in los.iter() {
            if entry.header == header {
                if entry.tams_cycle_id >= cycle_id {
                    return false;
                }
                return entry.marked_cycle_id.swap(cycle_id, Ordering::AcqRel) != cycle_id;
            }
        }
        false
    }

    /// Returns true if an external LOS entry is live for `cycle_id` (born in this cycle or marked).
    pub(crate) fn is_external_los_live(&self, header: *mut ObjectHeader, cycle_id: u64) -> bool {
        let los = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in los.iter() {
            if entry.header == header {
                return entry.born_cycle_id >= cycle_id
                    || entry.marked_cycle_id.load(Ordering::Acquire) == cycle_id;
            }
        }
        false
    }

    /// Deallocates an external LOS entry's backing memory after its value has been dropped.
    ///
    /// # Safety
    /// The entry's value must already have been dropped (if needed) and no references may remain.
    pub(crate) unsafe fn dealloc_external_los(entry: &ExternalLosEntry) {
        // SAFETY: `entry.header` was placed at `raw + entry.payload_offset - HEADER_SIZE`.
        unsafe {
            let raw = entry
                .header
                .cast::<u8>()
                .sub(entry.payload_offset - HEADER_SIZE);
            dealloc(raw, entry.layout);
        }
    }
}

#[cfg(all(test, unix, target_pointer_width = "64", not(miri)))]
mod tests {
    use super::*;
    use crate::arena::{BLOCK_SIZE, CARD_DIRTY, GEN_OLD, GEN_YOUNG};

    #[test]
    fn los_allocation_coalescing_sweep_and_external_checks() {
        // Reserve 6 blocks: allocate 4 single blocks, release them to free_singles/free_singles_zeroed,
        // then allocate a 4-block LOS span forcing coalescing of free_singles into free_spans.
        let arena = Arena::new_with_reserved_bytes(6 * BLOCK_SIZE, 6 * BLOCK_SIZE).expect("arena");

        // Overflow size error check.
        assert!(arena.allocate_large(usize::MAX, 16, 64, 1, 1).is_err());

        let mut singles = Vec::new();
        for _ in 0..4 {
            singles.push(arena.acquire_empty_block(1).expect("single"));
        }
        arena.reclaim_empty_blocks(&singles, false);
        // Move one single to free_singles_zeroed so both caches are exercised during coalescing.
        {
            let mut state = arena
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(idx) = state.free_singles.pop() {
                state.free_singles_zeroed.push(idx);
            }
            // Temporarily remove the remaining untouched tail span so allocation MUST coalesce singles.
            state.free_spans.clear();
        }
        let (los_hdr, is_ext, _) = arena
            .allocate_large(3 * BLOCK_SIZE, 16, 3 * BLOCK_SIZE, 1, 1)
            .expect("coalesced multi-block los");
        assert!(!is_ext);
        assert!(!los_hdr.is_null());

        // Mark a card dirty on the LOS block so sweep clears it and test promotion with has_ref_objects.
        // SAFETY: `los_hdr` lies inside a live Arena LOS span.
        unsafe {
            arena.mark_card_for_addr(los_hdr, 0);
            let blk = BlockHeader::from_interior_ptr(los_hdr.cast::<u8>());
            (&*blk).has_ref_objects.store(true, Ordering::Release);
            (&*blk).age.store(3, Ordering::Release);
            (&*blk).los_marked_cycle_id.store(2, Ordering::Release);
            (&*los_hdr).mark_word.store(LOS_BIT, Ordering::Release);
        }

        let types = crate::header::TypeTable::new();
        // Young sweep promotes the marked LOS span and marks its cards dirty because has_ref_objects is true.
        let res1 = arena.sweep_arena_los_spans(false, 2, 1, &types);
        assert_eq!(res1.swept_objects, 0);
        assert_eq!(res1.promoted_objects, 1);

        // Full sweep with unmarked cycle 3 reclaims the LOS span.
        let res2 = arena.sweep_arena_los_spans(true, 3, 1, &types);
        assert_eq!(res2.swept_objects, 1);

        // Empty deferred sweep early return, then actual deferred reclaim.
        arena.reclaim_deferred_los_spans(&[], false);
        arena.reclaim_deferred_los_spans(&res2.deferred_destroy, true);

        // External LOS TAMS & unknown header checks.
        let ext_arena = Arena::new_with_reserved_bytes(usize::MAX, BLOCK_SIZE).expect("ext");
        let (ext_hdr, is_ext2, _) = ext_arena
            .allocate_large(BLOCK_SIZE + 256, 16, BLOCK_SIZE + 256, 5, 5)
            .expect("ext los");
        assert!(is_ext2);
        // TAMS cycle_id <= entry.tams_cycle_id returns false (newborn).
        assert!(!ext_arena.try_mark_external_los(ext_hdr, 5));
        assert!(ext_arena.try_mark_external_los(ext_hdr, 6));
        assert!(!ext_arena.try_mark_external_los(std::ptr::null_mut(), 6));
        assert!(ext_arena.is_external_los_live(ext_hdr, 6));
        assert!(!ext_arena.is_external_los_live(std::ptr::null_mut(), 6));

        // Exercise selective card-tracked pre-zeroing (`prezero_reclaimed_los_block`),
        // full-sweep `do_decommit = true`, and `reclaim_deferred_los_spans` with `do_decommit = true`.
        let decommit_arena =
            Arena::new_with_reserved_bytes(2 * 1024 * 1024, 8 * 1024 * 1024).expect("decommit");
        let mut init_blocks = Vec::new();
        for _ in 0..70 {
            init_blocks.push(decommit_arena.acquire_empty_block(1).expect("init blk"));
        }
        decommit_arena.reclaim_empty_blocks(&init_blocks, false);

        // 1-block young ReferenceArray LOS -> selective card prezero path on young sweep (`do_decommit = false`).
        let rarr_types = crate::header::TypeTable::new();
        let rarr_tid = rarr_types.register(crate::TypeDescriptor {
            kind: crate::FlatObjectKind::ReferenceArray,
            instance_size: 0,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 99,
            klass_owner: None,
        });
        let (rarr_los, is_ext_r, _) = decommit_arena
            .allocate_large(20 * 1024, 16, 20 * 1024, 1, 1)
            .expect("1-block ref array los");
        assert!(!is_ext_r);
        // SAFETY: `rarr_los` is a live 1-block Arena LOS header.
        unsafe {
            (*rarr_los).init(LOS_BIT, rarr_tid, 2048);
            decommit_arena.mark_card_for_addr(rarr_los, 0);
            decommit_arena.mark_card_for_addr(rarr_los, 4096);
            let blk = BlockHeader::from_interior_ptr(rarr_los.cast::<u8>());
            (&*blk)
                .dirty_payload_end
                .store(DIRTY_WAS_FULLY_ZEROED | 4096, Ordering::Release);
        }
        let r_res = decommit_arena.sweep_arena_los_spans(false, 2, 2, &rarr_types);
        assert_eq!(r_res.swept_objects, 1);

        // Deferred-destroy (`HAS_DROP_BIT`) + multi-block LOS reclaimed under `is_full = true`
        // (`do_decommit = true` since `initialized_blocks >= 70 > 64`).
        let (drop_los, is_ext_d, _) = decommit_arena
            .allocate_large(20 * 1024, 16, 20 * 1024, 1, 1)
            .expect("drop los");
        assert!(!is_ext_d);
        // SAFETY: `drop_los` is a live 1-block Arena LOS header.
        unsafe {
            (*drop_los).init(LOS_BIT | crate::header::HAS_DROP_BIT, rarr_tid, 10);
        }
        let (multi_los, is_ext_m, _) = decommit_arena
            .allocate_large(2 * BLOCK_SIZE, 16, 2 * BLOCK_SIZE, 1, 1)
            .expect("multi los");
        assert!(!is_ext_m);
        // SAFETY: `multi_los` is a live 2-block Arena LOS header.
        unsafe {
            (*multi_los).init(LOS_BIT, rarr_tid, 10);
        }
        let full_res = decommit_arena.sweep_arena_los_spans(true, 3, 2, &rarr_types);
        assert_eq!(full_res.swept_objects, 2);
        assert_eq!(full_res.deferred_destroy.len(), 1);
        decommit_arena.reclaim_deferred_los_spans(&full_res.deferred_destroy, true);

        // Silence unused imports when cfg differs.
        let _ = (CARD_DIRTY, GEN_OLD, GEN_YOUNG);
    }
}
