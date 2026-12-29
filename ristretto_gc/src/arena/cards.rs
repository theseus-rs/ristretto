use super::{
    Arena, BLOCK_MASK, BlockHeader, CARD_CLEAN, CARD_DIRTY, CARD_RETAINED, CARD_SHIFT,
    CARDS_PER_BLOCK,
};
use crate::header::ObjectHeader;
use std::sync::atomic::Ordering;

impl Arena {
    /// Returns the biased card-table base pointer for 2-instruction native JIT card marks:
    /// `*(card_table_bias.wrapping_add(obj_addr >> CARD_SHIFT)) = CARD_DIRTY`.
    /// Returns null on slab targets, which use inline per-block cards.
    #[inline]
    #[must_use]
    pub fn card_table_bias(&self) -> *mut u8 {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            self.card_table_bias
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            std::ptr::null_mut()
        }
    }

    /// Fast card-mark write barrier for an object at `header_ptr` (and optional field `slot_addr`).
    ///
    /// # Safety
    /// `header_ptr` must be null or point to a valid live [`ObjectHeader`] in this arena.
    #[inline]
    pub unsafe fn mark_card_for_addr(&self, header_ptr: *mut ObjectHeader, slot_addr: usize) {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let addr = if slot_addr != 0 {
                slot_addr
            } else {
                header_ptr as usize
            };
            if addr >= self.arena_base && addr < self.arena_end {
                let idx = (addr - self.arena_base) >> CARD_SHIFT;
                if idx < self.card_table_len {
                    // Full SeqCst fence closes the Dekker store-load race against concurrent
                    // `scan_and_clear_dirty_cards` (`swap(CARD_CLEAN, AcqRel)` + `fence(SeqCst)` +
                    // field `load(Acquire)`), ensuring the preceding reference store is globally
                    // visible before we observe or dirty the card byte.
                    std::sync::atomic::fence(Ordering::SeqCst);
                    // SAFETY: `idx < self.card_table_len` within owned `card_table`.
                    let card = unsafe { &*self.card_table_ptr.add(idx) };
                    if card.load(Ordering::Relaxed) != CARD_DIRTY {
                        card.store(CARD_DIRTY, Ordering::Release);
                    }
                    return;
                }
            }
            if header_ptr.is_null() {
                return;
            }
            // SAFETY: caller passes a valid live `ObjectHeader`.
            let hdr = unsafe { &*header_ptr };
            if hdr.is_external_los() {
                // External LOS fallback card mark.
                self.mark_external_los_card(header_ptr);
                return;
            }
            // Overflow slab Immix block (64 KiB-aligned with inline per-block cards).
            // SAFETY: non-external object outside the contiguous mmap arena lives in a 64 KiB slab.
            let block = unsafe { BlockHeader::from_interior_ptr(header_ptr.cast::<u8>()) };
            let offset = if slot_addr != 0 {
                slot_addr & BLOCK_MASK
            } else {
                (header_ptr as usize) & BLOCK_MASK
            };
            // SAFETY: `block` is a valid 64 KiB-aligned `BlockHeader`.
            unsafe {
                (&*block).mark_inline_card(offset);
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            if header_ptr.is_null() {
                return;
            }
            // SAFETY: caller passes a valid live `ObjectHeader`.
            let hdr = unsafe { &*header_ptr };
            if hdr.is_external_los() {
                self.mark_external_los_card(header_ptr);
                return;
            }
            // SAFETY: non-external object lives inside a 64 KiB-aligned Immix block.
            let block = unsafe { BlockHeader::from_interior_ptr(header_ptr.cast::<u8>()) };
            let offset = if slot_addr != 0 {
                slot_addr & BLOCK_MASK
            } else {
                (header_ptr as usize) & BLOCK_MASK
            };
            // SAFETY: `block` is a valid aligned `BlockHeader`.
            unsafe {
                (&*block).mark_inline_card(offset);
            }
        }
    }

    /// Marks every 512-byte card overlapping `[header_ptr + start_offset .. header_ptr + end_offset)` dirty.
    ///
    /// # Safety
    /// `header_ptr` must point to a valid live object allocated in this arena.
    #[inline]
    pub unsafe fn mark_card_range_for_addr(
        &self,
        header_ptr: *mut ObjectHeader,
        start_offset: usize,
        end_offset: usize,
    ) {
        if header_ptr.is_null() || start_offset >= end_offset {
            return;
        }
        let start_addr = (header_ptr as usize).saturating_add(start_offset);
        let last_addr = (header_ptr as usize).saturating_add(end_offset - 1);
        // Single upfront SeqCst fence orders all preceding reference stores in the range
        // before checking/dirtying cards against concurrent `scan_and_clear_dirty_cards`.
        std::sync::atomic::fence(Ordering::SeqCst);
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            if start_addr >= self.arena_base && last_addr < self.arena_end {
                let first_idx = (start_addr - self.arena_base) >> CARD_SHIFT;
                let last_idx = ((last_addr - self.arena_base) >> CARD_SHIFT)
                    .min(self.card_table_len.saturating_sub(1));
                for idx in first_idx..=last_idx {
                    // SAFETY: `idx < self.card_table_len`.
                    let card = unsafe { &*self.card_table_ptr.add(idx) };
                    if card.load(Ordering::Relaxed) != CARD_DIRTY {
                        card.store(CARD_DIRTY, Ordering::Release);
                    }
                }
                return;
            }
            // SAFETY: caller guarantees `header_ptr` is a valid live `ObjectHeader`.
            let hdr = unsafe { &*header_ptr };
            if hdr.is_external_los() {
                self.mark_external_los_card(header_ptr);
                return;
            }
            // Overflow slab Immix block (64 KiB-aligned with inline per-block cards).
            // SAFETY: non-external object outside the contiguous mmap arena lives in a 64 KiB slab.
            let block = unsafe { BlockHeader::from_interior_ptr(header_ptr.cast::<u8>()) };
            let first_card = (start_addr & BLOCK_MASK) >> CARD_SHIFT;
            let last_card = (last_addr & BLOCK_MASK) >> CARD_SHIFT;
            for card_idx in first_card..=last_card {
                // SAFETY: `block` is a valid aligned `BlockHeader`.
                unsafe {
                    (&*block).mark_inline_card(card_idx << CARD_SHIFT);
                }
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            // SAFETY: caller guarantees `header_ptr` is a valid live `ObjectHeader`.
            let hdr = unsafe { &*header_ptr };
            if hdr.is_external_los() {
                self.mark_external_los_card(header_ptr);
                return;
            }
            // SAFETY: non-external object lives inside a 64 KiB-aligned Immix block.
            let block = unsafe { BlockHeader::from_interior_ptr(header_ptr.cast::<u8>()) };
            let first_card = (start_addr & BLOCK_MASK) >> CARD_SHIFT;
            let last_card = (last_addr & BLOCK_MASK) >> CARD_SHIFT;
            for card_idx in first_card..=last_card {
                // SAFETY: `block` is a valid aligned `BlockHeader`.
                unsafe {
                    (&*block).mark_inline_card_unfenced(card_idx << CARD_SHIFT);
                }
            }
        }
    }

    pub(crate) fn mark_external_los_card(&self, header_ptr: *mut ObjectHeader) {
        std::sync::atomic::fence(Ordering::SeqCst);
        // SAFETY: caller guarantees `header_ptr` is a live external LOS `ObjectHeader`.
        let hdr = unsafe { &*header_ptr };
        if (hdr.mark_word.load(Ordering::Relaxed) & crate::header::EXTERNAL_LOS_DIRTY_BIT) != 0 {
            return;
        }
        let guard = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in guard.iter() {
            if entry.header == header_ptr {
                entry.dirty_card.store(CARD_DIRTY, Ordering::SeqCst);
                hdr.mark_word
                    .fetch_or(crate::header::EXTERNAL_LOS_DIRTY_BIT, Ordering::Release);
                return;
            }
        }
    }

    pub(crate) fn mark_external_los_card_retained(&self, header_ptr: *mut ObjectHeader) {
        let guard = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in guard.iter() {
            if entry.header == header_ptr {
                let _ = entry.dirty_card.compare_exchange(
                    CARD_CLEAN,
                    CARD_RETAINED,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
                return;
            }
        }
    }

    /// Retains a single scanned card index (`0..CARDS_PER_BLOCK`) inside `block` (or any card
    /// index within a contiguous multi-block Arena LOS span) for the *next* Young GC's `RootScan`
    /// without overwriting a concurrent mutator's fresh [`CARD_DIRTY`] mark needed by `Remark`.
    ///
    /// # Safety
    /// `block` must point to a valid live head [`BlockHeader`] belonging to this arena.
    #[cfg_attr(
        not(all(unix, target_pointer_width = "64", not(miri))),
        expect(
            clippy::unused_self,
            reason = "contiguous arenas use self.card_table_ptr while slabs use inline block cards"
        )
    )]
    pub(crate) unsafe fn mark_card_index_retained(&self, block: *mut BlockHeader, card_idx: usize) {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            // SAFETY: `block` is a valid head block belonging to this arena.
            let hdr = unsafe { &*block };
            if hdr.block_index == u32::MAX {
                if let Some(slot) = hdr.cards.get(card_idx) {
                    let _ = slot.compare_exchange(
                        CARD_CLEAN,
                        CARD_RETAINED,
                        Ordering::Release,
                        Ordering::Relaxed,
                    );
                }
                return;
            }
            let span_cards = (hdr.span_blocks.max(1) as usize) * CARDS_PER_BLOCK;
            if card_idx >= span_cards {
                return;
            }
            let start_block = hdr.block_index as usize;
            let idx = start_block * CARDS_PER_BLOCK + card_idx;
            if idx < self.card_table_len {
                // SAFETY: `idx < self.card_table_len`.
                let slot = unsafe { &*self.card_table_ptr.add(idx) };
                let _ = slot.compare_exchange(
                    CARD_CLEAN,
                    CARD_RETAINED,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            if card_idx >= CARDS_PER_BLOCK {
                return;
            }
            // SAFETY: `block` is a valid slab block.
            let hdr = unsafe { &*block };
            if let Some(slot) = hdr.cards.get(card_idx) {
                let _ = slot.compare_exchange(
                    CARD_CLEAN,
                    CARD_RETAINED,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
            }
        }
    }

    /// Marks every card covering `span_blocks` starting at `block` dirty.
    ///
    /// Used when promoting a multi-block Arena LOS span to `GEN_OLD` so the next
    /// young collection scans it for any references to still-young objects.
    ///
    /// # Safety
    /// `block` must point to a valid live [`BlockHeader`] belonging to this arena.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    pub(crate) unsafe fn mark_span_cards_dirty(&self, block: *mut BlockHeader, span_blocks: usize) {
        // SAFETY: `block` is a valid block belonging to this arena.
        let hdr = unsafe { &*block };
        if hdr.block_index == u32::MAX {
            for card in &hdr.cards {
                card.store(CARD_DIRTY, Ordering::Release);
            }
            return;
        }
        let start_block = hdr.block_index as usize;
        let first_card = start_block * CARDS_PER_BLOCK;
        let count = span_blocks * CARDS_PER_BLOCK;
        let end_card = (first_card + count).min(self.card_table_len);
        for c in first_card..end_card {
            // SAFETY: `c < self.card_table_len`.
            let slot = unsafe { &*self.card_table_ptr.add(c) };
            slot.store(CARD_DIRTY, Ordering::Release);
        }
    }

    /// Clears flat card-table entries for a reclaimed block span on 64-bit Unix.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    pub(super) fn clear_span_cards(&self, start_block: usize, span_blocks: usize) {
        let first_card = start_block * CARDS_PER_BLOCK;
        let count = span_blocks * CARDS_PER_BLOCK;
        let end_card = (first_card + count).min(self.card_table_len);
        for c in first_card..end_card {
            // SAFETY: `c < self.card_table_len`.
            let slot = unsafe { &*self.card_table_ptr.add(c) };
            if slot.load(Ordering::Relaxed) != CARD_CLEAN {
                slot.store(CARD_CLEAN, Ordering::Relaxed);
            }
        }
    }

    /// Returns `true` if the card covering `slot_addr` (or `header_ptr` when `slot_addr == 0`)
    /// is currently marked `CARD_DIRTY`. Used by the heap-invariant verifier.
    ///
    /// # Safety
    /// `header_ptr` must point to a valid live [`ObjectHeader`] in this arena.
    #[must_use]
    pub(crate) unsafe fn is_card_dirty_for_addr(
        &self,
        header_ptr: *mut ObjectHeader,
        slot_addr: usize,
    ) -> bool {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let addr = if slot_addr != 0 {
                slot_addr
            } else {
                header_ptr as usize
            };
            if addr >= self.arena_base && addr < self.arena_end {
                let idx = (addr - self.arena_base) >> CARD_SHIFT;
                if idx < self.card_table_len {
                    // SAFETY: `idx < self.card_table_len`.
                    return unsafe { (*self.card_table_ptr.add(idx)).load(Ordering::Acquire) }
                        != CARD_CLEAN;
                }
            }
            if !header_ptr.is_null() {
                // SAFETY: caller guarantees `header_ptr` is a live `ObjectHeader`.
                let hdr = unsafe { &*header_ptr };
                if !hdr.is_external_los() && self.has_overflow_slabs.load(Ordering::Acquire) {
                    // SAFETY: non-external object outside contiguous arena lives in an overflow slab.
                    let block = unsafe { BlockHeader::from_interior_ptr(header_ptr.cast::<u8>()) };
                    let card_idx = (addr & BLOCK_MASK) >> CARD_SHIFT;
                    // SAFETY: `block` is a valid aligned `BlockHeader`.
                    return unsafe { (&*block).cards.get(card_idx) }
                        .is_some_and(|slot| slot.load(Ordering::Acquire) != CARD_CLEAN);
                }
            }
            let guard = self
                .external_los
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .find(|entry| entry.header == header_ptr)
                .is_some_and(|entry| entry.dirty_card.load(Ordering::Acquire) != CARD_CLEAN)
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            if header_ptr.is_null() {
                return false;
            }
            // SAFETY: caller guarantees `header_ptr` is a live `ObjectHeader`.
            let hdr = unsafe { &*header_ptr };
            if hdr.is_external_los() {
                let guard = self
                    .external_los
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                return guard
                    .iter()
                    .find(|entry| entry.header == header_ptr)
                    .is_some_and(|entry| entry.dirty_card.load(Ordering::Acquire) != CARD_CLEAN);
            }
            // SAFETY: non-external object lives inside a 64 KiB-aligned Immix block.
            let block = unsafe { BlockHeader::from_interior_ptr(header_ptr.cast::<u8>()) };
            let offset = if slot_addr != 0 {
                slot_addr & BLOCK_MASK
            } else {
                (header_ptr as usize) & BLOCK_MASK
            };
            let card_idx = offset >> CARD_SHIFT;
            // SAFETY: `block` is a valid aligned `BlockHeader`.
            unsafe { (&*block).cards.get(card_idx) }
                .is_some_and(|slot| slot.load(Ordering::Acquire) != CARD_CLEAN)
        }
    }

    /// Snapshots and clears every dirty card in `block` (`span_blocks` contiguous blocks),
    /// invoking `sink(card_idx)` for each card observed as [`CARD_DIRTY`] (and, when
    /// `include_retained` is `true`, [`CARD_RETAINED`] cards carried over from the previous cycle).
    ///
    /// Designed for the asymmetric pre-handshake clear / post-handshake scan protocol:
    /// clearing cards before a mutator handshake guarantees that any concurrent mutator
    /// store racing the clear is visible when `sink`'s recorded cards are scanned after
    /// the handshake, without requiring a `SeqCst` fence on mutator write barriers.
    ///
    /// # Safety
    /// `block` must point to a valid live [`BlockHeader`] belonging to this arena.
    pub unsafe fn snapshot_and_clear_dirty_cards(
        &self,
        block: *mut BlockHeader,
        span_blocks: usize,
        include_retained: bool,
        mut sink: impl FnMut(usize),
    ) {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            // SAFETY: `block` is a valid block belonging to this arena.
            let hdr = unsafe { &*block };
            if hdr.block_index == u32::MAX {
                // SAFETY: `hdr.cards` is a contiguous `[AtomicU8; CARDS_PER_BLOCK]` array.
                unsafe {
                    crate::simd::visit_dirty_cards(
                        hdr.cards.as_ptr(),
                        hdr.cards.len(),
                        CARD_CLEAN,
                        |idx| {
                            if let Some(slot) = hdr.cards.get(idx) {
                                let state = slot.load(Ordering::Relaxed);
                                if state == CARD_DIRTY
                                    || (include_retained && state == CARD_RETAINED)
                                {
                                    slot.store(CARD_CLEAN, Ordering::Release);
                                    sink(idx);
                                }
                            }
                        },
                    );
                }
                return;
            }
            let start_block = hdr.block_index as usize;
            let first_card = start_block * CARDS_PER_BLOCK;
            let count = span_blocks * CARDS_PER_BLOCK;
            let end_card = (first_card + count).min(self.card_table_len);
            if first_card < end_card {
                let len = end_card - first_card;
                // SAFETY: `first_card..end_card` lies within `self.card_table_ptr`.
                let base = unsafe { self.card_table_ptr.add(first_card) };
                // SAFETY: `base..base+len` is valid contiguous card table memory.
                unsafe {
                    crate::simd::visit_dirty_cards(base, len, CARD_CLEAN, |rel| {
                        let slot = &*base.add(rel);
                        let state = slot.load(Ordering::Relaxed);
                        if state == CARD_DIRTY || (include_retained && state == CARD_RETAINED) {
                            slot.store(CARD_CLEAN, Ordering::Release);
                            sink(rel);
                        }
                    });
                }
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let _ = span_blocks;
            // SAFETY: `block` is a valid slab block.
            let hdr = unsafe { &*block };
            // SAFETY: `hdr.cards` is a contiguous `[AtomicU8; CARDS_PER_BLOCK]` array.
            unsafe {
                crate::simd::visit_dirty_cards(
                    hdr.cards.as_ptr(),
                    hdr.cards.len(),
                    CARD_CLEAN,
                    |idx| {
                        if let Some(slot) = hdr.cards.get(idx) {
                            let state = slot.load(Ordering::Relaxed);
                            if state == CARD_DIRTY || (include_retained && state == CARD_RETAINED) {
                                slot.store(CARD_CLEAN, Ordering::Release);
                                sink(idx);
                            }
                        }
                    },
                );
            }
        }
    }

    /// Scans dirty cards in an OLD block (using the flat table for contiguous arenas and
    /// inline cards for slabs), clearing each dirty card to `CARD_CLEAN`
    /// before invoking `visitor(card_idx)`. If `visitor` returns `true` (indicating
    /// the card still references at least one young object), the card is re-marked
    /// `CARD_DIRTY` so subsequent young collections continue scanning it until all
    /// referenced young targets are promoted or overwritten.
    ///
    /// # Safety
    /// `block` must point to a valid live [`BlockHeader`] belonging to this arena.
    pub unsafe fn scan_and_clear_dirty_cards(
        &self,
        block: *mut BlockHeader,
        span_blocks: usize,
        mut visitor: impl FnMut(usize) -> bool,
    ) {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            // SAFETY: `block` is a valid block belonging to this arena.
            let hdr = unsafe { &*block };
            if hdr.block_index == u32::MAX {
                // SAFETY: `hdr.cards` is a contiguous `[AtomicU8; CARDS_PER_BLOCK]` array.
                unsafe {
                    crate::simd::visit_dirty_cards(
                        hdr.cards.as_ptr(),
                        hdr.cards.len(),
                        CARD_CLEAN,
                        |idx| {
                            if let Some(slot) = hdr.cards.get(idx)
                                && slot.load(Ordering::Relaxed) != CARD_CLEAN
                                && slot.swap(CARD_CLEAN, Ordering::AcqRel) != CARD_CLEAN
                            {
                                std::sync::atomic::fence(Ordering::SeqCst);
                                if visitor(idx) {
                                    slot.store(CARD_DIRTY, Ordering::Release);
                                }
                            }
                        },
                    );
                }
                return;
            }
            let start_block = hdr.block_index as usize;
            let first_card = start_block * CARDS_PER_BLOCK;
            let count = span_blocks * CARDS_PER_BLOCK;
            let end_card = (first_card + count).min(self.card_table_len);
            if first_card < end_card {
                let len = end_card - first_card;
                // SAFETY: `first_card..end_card` lies within `self.card_table_ptr`.
                let base = unsafe { self.card_table_ptr.add(first_card) };
                // SAFETY: `base..base+len` is valid contiguous card table memory.
                unsafe {
                    crate::simd::visit_dirty_cards(base, len, CARD_CLEAN, |rel| {
                        let slot = &*base.add(rel);
                        if slot.load(Ordering::Relaxed) != CARD_CLEAN
                            && slot.swap(CARD_CLEAN, Ordering::AcqRel) != CARD_CLEAN
                        {
                            // SeqCst fence pairs with mutator write barrier fence to prevent
                            // Store-Load reordering of `CARD_CLEAN` past field loads in `visitor`.
                            std::sync::atomic::fence(Ordering::SeqCst);
                            if visitor(rel) {
                                slot.store(CARD_DIRTY, Ordering::Release);
                            }
                        }
                    });
                }
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let _ = span_blocks;
            // SAFETY: `block` is a valid slab block.
            let hdr = unsafe { &*block };
            // SAFETY: `hdr.cards` is a contiguous `[AtomicU8; CARDS_PER_BLOCK]` array.
            unsafe {
                crate::simd::visit_dirty_cards(
                    hdr.cards.as_ptr(),
                    hdr.cards.len(),
                    CARD_CLEAN,
                    |idx| {
                        if let Some(slot) = hdr.cards.get(idx)
                            && slot.load(Ordering::Relaxed) != CARD_CLEAN
                            && slot.swap(CARD_CLEAN, Ordering::AcqRel) != CARD_CLEAN
                        {
                            std::sync::atomic::fence(Ordering::SeqCst);
                            if visitor(idx) {
                                slot.store(CARD_DIRTY, Ordering::Release);
                            }
                        }
                    },
                );
            }
        }
    }
}

#[cfg(all(test, unix, target_pointer_width = "64", not(miri)))]
mod tests {
    use super::*;
    use crate::arena::{BLOCK_HEADER_SIZE, BLOCK_SIZE, CARD_SIZE};

    #[test]
    fn cards_cover_contiguous_overflow_slab_and_external_los() {
        // Reserve 1 contiguous block with slab overflow enabled so block 2 is an overflow slab
        // and a 2-block LOS allocation becomes an external LOS entry.
        let arena = Arena::new_with_reserved_bytes(usize::MAX, BLOCK_SIZE).expect("arena");

        let contig_blk = arena.acquire_empty_block(1).expect("contiguous block");
        let overflow_blk = arena.acquire_empty_block(1).expect("overflow slab block");
        let (ext_hdr, is_ext, _) = arena
            .allocate_large(BLOCK_SIZE + 128, 16, BLOCK_SIZE + 128, 1, 1)
            .expect("external los");
        assert!(is_ext);
        // SAFETY: `ext_hdr` is freshly allocated external LOS storage owned by `arena`.
        unsafe {
            (*ext_hdr).init(
                crate::header::EXTERNAL_LOS_BIT | crate::header::LOS_BIT,
                0,
                0,
            );
        }

        // Null header and empty range early returns.
        // SAFETY: null header is explicitly handled by returning early.
        unsafe {
            arena.mark_card_for_addr(std::ptr::null_mut(), 0);
            arena.mark_card_range_for_addr(std::ptr::null_mut(), 0, 64);
            arena.mark_card_range_for_addr(ext_hdr, 64, 64);
            assert!(!arena.is_card_dirty_for_addr(std::ptr::null_mut(), 0));
        }

        // Contiguous block: mark_card_for_addr, is_card_dirty_for_addr(slot_addr == 0),
        // mark_card_index_retained out-of-range, and scan_and_clear_dirty_cards (retain + clear).
        // SAFETY: `contig_blk` is a live 64 KiB block with space at `BLOCK_HEADER_SIZE`.
        let contig_obj = unsafe {
            contig_blk
                .cast::<u8>()
                .add(BLOCK_HEADER_SIZE)
                .cast::<ObjectHeader>()
        };
        // SAFETY: `contig_obj` lies inside `contig_blk`.
        unsafe {
            arena.mark_card_for_addr(contig_obj, 0);
            assert!(arena.is_card_dirty_for_addr(contig_obj, 0));
            arena.mark_card_index_retained(contig_blk, CARDS_PER_BLOCK + 5);
            arena.mark_card_index_retained(contig_blk, 10);

            let mut visited = Vec::new();
            arena.scan_and_clear_dirty_cards(contig_blk, 1, |idx| {
                visited.push(idx);
                // Keep card 10 dirty, clear others.
                idx == 10
            });
            assert!(visited.contains(&10));
            assert!(!arena.is_card_dirty_for_addr(contig_obj, 0));

            let mut second_pass = Vec::new();
            arena.scan_and_clear_dirty_cards(contig_blk, 1, |idx| {
                second_pass.push(idx);
                false
            });
            assert_eq!(second_pass, vec![10]);

            // Exercise `snapshot_and_clear_dirty_cards` with `CARD_RETAINED` and `include_retained = false/true`.
            arena.mark_card_index_retained(contig_blk, 11);
            let mut snap_no_ret = Vec::new();
            arena.snapshot_and_clear_dirty_cards(contig_blk, 1, false, |idx| snap_no_ret.push(idx));
            assert_eq!(snap_no_ret.len(), 0);
            let mut snap_with_ret = Vec::new();
            arena.snapshot_and_clear_dirty_cards(contig_blk, 1, true, |idx| {
                snap_with_ret.push(idx);
            });
            assert_eq!(snap_with_ret, vec![11]);
        }

        // Overflow slab block: mark_card_for_addr (slot_addr == 0 and != 0), is_card_dirty_for_addr,
        // mark_all_cards_dirty, mark_card_index_retained, snapshot_and_clear_dirty_cards, and scan_and_clear_dirty_cards.
        // SAFETY: `overflow_blk` is a live 64 KiB aligned slab block.
        let overflow_obj = unsafe {
            overflow_blk
                .cast::<u8>()
                .add(BLOCK_HEADER_SIZE)
                .cast::<ObjectHeader>()
        };
        // SAFETY: `overflow_obj` is valid zeroed memory inside `overflow_blk` (flags == 0 => not external LOS).
        unsafe {
            let slot_addr = (overflow_obj as usize) + CARD_SIZE;
            arena.mark_card_for_addr(overflow_obj, slot_addr);
            assert!(arena.is_card_dirty_for_addr(overflow_obj, slot_addr));
            assert!(!arena.is_card_dirty_for_addr(overflow_obj, 0));

            arena.mark_span_cards_dirty(overflow_blk, 1);
            assert!(arena.is_card_dirty_for_addr(overflow_obj, 0));

            let mut seen = Vec::new();
            arena.scan_and_clear_dirty_cards(overflow_blk, 1, |idx| {
                seen.push(idx);
                idx == 5
            });
            assert_eq!(seen.len(), CARDS_PER_BLOCK);

            let mut retained = Vec::new();
            arena.scan_and_clear_dirty_cards(overflow_blk, 1, |idx| {
                retained.push(idx);
                false
            });
            assert_eq!(retained, vec![5]);

            arena.mark_card_index_retained(overflow_blk, 7);
            let mut slab_snap = Vec::new();
            arena.snapshot_and_clear_dirty_cards(overflow_blk, 1, true, |idx| slab_snap.push(idx));
            assert_eq!(slab_snap, vec![7]);
        }

        // External LOS: mark_card_range_for_addr, mark_external_los_card_retained, and is_card_dirty_for_addr.
        // SAFETY: `ext_hdr` is a live external LOS header in `arena`.
        unsafe {
            assert!(!arena.is_card_dirty_for_addr(ext_hdr, 0));
            arena.mark_external_los_card_retained(ext_hdr);
            assert!(arena.is_card_dirty_for_addr(ext_hdr, 0));
            arena.mark_card_range_for_addr(ext_hdr, 0, 128);
            assert!(arena.is_card_dirty_for_addr(ext_hdr, 0));
        }
    }
}
