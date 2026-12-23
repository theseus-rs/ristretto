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
