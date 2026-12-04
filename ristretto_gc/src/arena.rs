#![expect(
    clippy::cast_ptr_alignment,
    reason = "Immix blocks are 64 KiB aligned and objects are 16-byte granule aligned"
)]

//! Immix 64 KiB block arena, 256-byte line-mark tables, 512-byte card table,
//! and coalescing block-span Large Object Space (LOS).
//!
//! - On 64-bit Unix (non-Miri): reserves a 64 KiB-aligned contiguous virtual-memory
//!   arena via `mmap`, paired with a dense flat card table for 2-instruction JIT
//!   card marks and user-space coalescing block spans (zero `mmap`/`munmap` syscalls
//!   on hot 32 KiB–1 MiB arrays, `madvise(MADV_DONTNEED)` when trimming idle blocks).
//! - On 32-bit targets, non-Unix platforms, and Miri: allocates 64 KiB-aligned slab blocks via
//!   `std::alloc` with inline per-block card tables and strict-provenance pointer
//!   arithmetic (`ptr.map_addr(|a| a & !BLOCK_MASK)`).

use crate::error::{Error, Result};
use crate::header::{HEADER_SIZE, ObjectHeader, align_granule};
use portable_atomic::AtomicU64;
use std::alloc::{Layout, alloc_zeroed, dealloc};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use std::collections::BTreeMap;
#[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering};

/// Size of one Immix block (64 KiB).
pub const BLOCK_SIZE: usize = 65_536;
/// `1 << 16 == 65_536`.
pub const BLOCK_SHIFT: usize = 16;
/// Bitmask for offsets within a 64 KiB block.
pub const BLOCK_MASK: usize = BLOCK_SIZE - 1;

/// Size of one Immix line (256 bytes).
pub const LINE_SIZE: usize = 256;
/// `1 << 8 == 256`.
pub const LINE_SHIFT: usize = 8;
/// Total lines per 64 KiB block.
pub const LINES_PER_BLOCK: usize = BLOCK_SIZE / LINE_SIZE;

/// Size of one generational card (512 bytes).
pub const CARD_SIZE: usize = 512;
/// `1 << 9 == 512`.
pub const CARD_SHIFT: usize = 9;
/// Total cards per 64 KiB block.
pub const CARDS_PER_BLOCK: usize = BLOCK_SIZE / CARD_SIZE;

/// Card table byte value for a dirty card (`HotSpot` convention: `mov [card], 0`).
pub const CARD_DIRTY: u8 = 0;
/// Card table byte value for a clean card.
pub const CARD_CLEAN: u8 = 1;

/// Bytes reserved at the start of every 64 KiB block for [`BlockHeader`] (6 lines = 1536 B,
/// card-aligned to 3 × 512 B).
pub const BLOCK_HEADER_SIZE: usize = 1536;
/// First line index usable for object payloads (`1536 / 256 == 6`).
pub const FIRST_USABLE_LINE: usize = BLOCK_HEADER_SIZE / LINE_SIZE;
/// Bitmask of reserved header lines (`0..6`).
const HEADER_LINES_MASK: u64 = (1u64 << FIRST_USABLE_LINE) - 1;
/// Usable payload bytes per 64 KiB block (`64_000` bytes, 97.66% utilization).
pub const USABLE_BLOCK_BYTES: usize = BLOCK_SIZE - BLOCK_HEADER_SIZE;
/// First card index covering usable object payload (`1536 / 512 == 3`).
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
const FIRST_PAYLOAD_CARD: usize = BLOCK_HEADER_SIZE / CARD_SIZE;
/// Top bit of `BlockHeader::dirty_payload_end` recording that a 1-block LOS span had
/// 100% zero payload and 100% `CARD_CLEAN` cards at allocation time (enabling sound
/// card-tracked selective re-zeroing for dead `GEN_YOUNG` reference arrays).
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
const DIRTY_WAS_FULLY_ZEROED: u32 = 1 << 31;

const _: () = assert!(BLOCK_HEADER_SIZE.is_multiple_of(CARD_SIZE));

/// Maximum aligned object size (including 16-byte header) allocated inside Immix TLAB blocks.
/// Larger objects allocate in Large Object Space (block spans or external LOS).
pub const MAX_IMMIX_OBJECT_SIZE: usize = 16_384;

/// Blocks with at most this many marked lines (out of 250 usable) are recycled for hole allocation.
pub const RECYCLE_LINE_LIMIT: usize = 234;

/// Block lifecycle states.
pub const BLOCK_STATE_FREE: u8 = 0;
pub const BLOCK_STATE_ALLOCATING: u8 = 1;
pub const BLOCK_STATE_FULL: u8 = 2;
pub const BLOCK_STATE_RECYCLABLE: u8 = 3;
pub const BLOCK_STATE_LARGE: u8 = 4;
pub const BLOCK_STATE_LARGE_CONT: u8 = 5;

/// Young generation marker on a block.
pub const GEN_YOUNG: u8 = 0;
/// Old generation marker on a block.
pub const GEN_OLD: u8 = 1;

/// Record of an object inside an Immix block that requires Rust `Drop`,
/// `Finalize`, `HeapOwner`, or cold `handle_index` cleanup when swept.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DropEntry {
    pub header: *mut ObjectHeader,
    pub charged_bytes: usize,
}

// SAFETY: `DropEntry` carries raw pointers owned by the collector's heap and only
// dereferenced under the collector's sweep synchronization.
unsafe impl Send for DropEntry {}
// SAFETY: guarded by `Mutex` inside `DropList`.
unsafe impl Sync for DropEntry {}

/// Lazily allocated side list for blocks that contain objects with `HAS_DROP_BIT`.
/// Pure flat Java blocks never allocate a `DropList`.
#[derive(Debug, Default)]
pub(crate) struct DropList {
    pub entries: Mutex<Vec<DropEntry>>,
}

/// Metadata header occupying the first 1536 bytes (lines `0..6`) of every 64 KiB Immix block.
#[repr(C, align(64))]
pub struct BlockHeader {
    /// Index in the contiguous arena (`u32::MAX` for standalone slab blocks).
    pub block_index: u32,
    /// Number of contiguous 64 KiB blocks in this span (`1` for Immix, `>= 1` for arena LOS).
    pub span_blocks: u32,
    /// Lifecycle state (`BLOCK_STATE_*`).
    pub state: AtomicU8,
    /// Generation (`GEN_YOUNG` or `GEN_OLD`).
    pub generation: AtomicU8,
    /// Survival count in young collections before promotion.
    pub age: AtomicU8,
    /// True if any object in this block has `HAS_DROP_BIT` or `HANDLE_REGISTERED_BIT`.
    pub has_drop_objects: AtomicBool,
    /// Monotonic GC cycle ID during which this block is participating in sweep (`0` if not).
    pub sweep_cycle_id: AtomicU32,
    /// For Arena LOS head blocks: monotonic `cycle_id` when this LOS object was last marked.
    pub los_marked_cycle_id: AtomicU32,
    /// Post-`RootScan` G1-TAMS birth cycle ID (`0` if born before `RootScan` completed).
    /// Blocks with `tams_cycle_id >= cur_cycle` are implicitly black and skipped by marking/SATB.
    pub tams_cycle_id: AtomicU32,
    /// High-water mark of non-zero payload bytes written past `BLOCK_HEADER_SIZE` (0 = guaranteed zeroed).
    pub dirty_payload_end: AtomicU32,
    /// Total charged bytes allocated in this block (for fast O(1) sweep refund when empty).
    pub charged_bytes: AtomicUsize,
    /// Total object count allocated in this block (for statistics).
    pub object_count: AtomicU32,
    /// Exact surviving object count tallied during `sweep_cycle_id`.
    pub cycle_live_objects: AtomicU32,
    /// Exact surviving charged bytes tallied during `sweep_cycle_id`.
    pub cycle_live_bytes: AtomicUsize,
    /// Lazily allocated side list of objects requiring drop/finalize/handle cleanup.
    pub(crate) drop_list: AtomicPtr<DropList>,
    /// Immutable-during-allocation bitmap of live lines from the last completed sweep
    /// (4 × u64 = 256 lines = 32 B). TLAB hole scanning reads ONLY this bitmap.
    pub prev_line_bitmap: [AtomicU64; 4],
    /// Live-line bitmap populated by the currently running GC mark phase
    /// (4 × u64 = 256 lines = 32 B). Never read by TLAB hole scanning.
    pub curr_line_bitmap: [AtomicU64; 4],
    /// Inline generational card table (`CARD_DIRTY = 0`, `CARD_CLEAN = 1`) for Wasm32/Miri.
    pub cards: [AtomicU8; CARDS_PER_BLOCK],
    /// 1 bit per 16-byte granule (`4096` bits = 512 B) recording valid object starts for
    /// O(1) dirty-card scanning in old blocks and O(1) interior-pointer validation.
    pub obj_start_bitmap: [AtomicU64; 64],
    /// 1 bit per 16-byte granule (`4096` bits = 512 B) recording cycle-scoped liveness marks.
    /// Zeroed at the start of every cycle so wraparound/stale marks are impossible and marking
    /// never dirties object headers!
    pub mark_bitmap: [AtomicU64; 64],
}

const _: () = assert!(size_of::<BlockHeader>() <= BLOCK_HEADER_SIZE);

/// Byte offset of [`BlockHeader::obj_start_bitmap`] within every 64 KiB Immix block
/// (exported for inline Cranelift JIT allocation).
pub const OBJ_START_BITMAP_OFFSET: usize = core::mem::offset_of!(BlockHeader, obj_start_bitmap);

impl std::fmt::Debug for BlockHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockHeader")
            .field("block_index", &self.block_index)
            .field("span_blocks", &self.span_blocks)
            .field("state", &self.state.load(Ordering::Relaxed))
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .field("age", &self.age.load(Ordering::Relaxed))
            .field(
                "has_drop_objects",
                &self.has_drop_objects.load(Ordering::Relaxed),
            )
            .field("charged_bytes", &self.charged_bytes.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl BlockHeader {
    /// Initializes a freshly allocated or reset block header in place.
    pub fn init(&mut self, block_index: u32, span_blocks: u32, state: u8) {
        self.block_index = block_index;
        self.span_blocks = span_blocks;
        self.state = AtomicU8::new(state);
        self.generation = AtomicU8::new(GEN_YOUNG);
        self.age = AtomicU8::new(0);
        self.has_drop_objects = AtomicBool::new(false);
        self.sweep_cycle_id = AtomicU32::new(0);
        self.los_marked_cycle_id = AtomicU32::new(0);
        self.tams_cycle_id = AtomicU32::new(0);
        self.dirty_payload_end = AtomicU32::new(0);
        self.charged_bytes = AtomicUsize::new(0);
        self.object_count = AtomicU32::new(0);
        self.cycle_live_objects = AtomicU32::new(0);
        self.cycle_live_bytes = AtomicUsize::new(0);
        self.drop_list = AtomicPtr::new(std::ptr::null_mut());
        // Reserve header lines `0..FIRST_USABLE_LINE` in `prev_line_bitmap`.
        self.prev_line_bitmap = [
            AtomicU64::new(HEADER_LINES_MASK),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
        ];
        self.curr_line_bitmap = [
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
        ];
        for card in &mut self.cards {
            *card = AtomicU8::new(CARD_CLEAN);
        }
        for word in &mut self.obj_start_bitmap {
            *word = AtomicU64::new(0);
        }
        for word in &mut self.mark_bitmap {
            *word = AtomicU64::new(0);
        }
    }

    /// Resets a completely empty block for immediate reuse without reallocating `DropList`.
    pub fn reset_for_reuse(&self, state: u8, span_blocks: u32) {
        // Clear any leftover drop entries while reusing the Vec allocation if present.
        let drop_ptr = self.drop_list.load(Ordering::Acquire);
        if !drop_ptr.is_null() {
            // SAFETY: collector owns the empty block exclusively during sweep/reset.
            let list = unsafe { &*drop_ptr };
            list.entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        self.generation.store(GEN_YOUNG, Ordering::Relaxed);
        self.age.store(0, Ordering::Relaxed);
        self.has_drop_objects.store(false, Ordering::Relaxed);
        self.charged_bytes.store(0, Ordering::Relaxed);
        self.object_count.store(0, Ordering::Relaxed);
        self.sweep_cycle_id.store(0, Ordering::Relaxed);
        self.los_marked_cycle_id.store(0, Ordering::Relaxed);
        self.tams_cycle_id.store(0, Ordering::Relaxed);
        self.cycle_live_objects.store(0, Ordering::Relaxed);
        self.cycle_live_bytes.store(0, Ordering::Relaxed);
        self.prev_line_bitmap[0].store(HEADER_LINES_MASK, Ordering::Relaxed);
        self.prev_line_bitmap[1].store(0, Ordering::Relaxed);
        self.prev_line_bitmap[2].store(0, Ordering::Relaxed);
        self.prev_line_bitmap[3].store(0, Ordering::Relaxed);
        for w in &self.curr_line_bitmap {
            w.store(0, Ordering::Relaxed);
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        for card in &self.cards {
            card.store(CARD_CLEAN, Ordering::Relaxed);
        }
        for word in &self.obj_start_bitmap {
            if word.load(Ordering::Relaxed) != 0 {
                word.store(0, Ordering::Relaxed);
            }
        }
        self.clear_mark_bitmap();
        // Invariant: `span_blocks` is only mutated when the collector owns the block exclusively.
        let _ = span_blocks;
        self.state.store(state, Ordering::Release);
    }

    /// Fast scalar-only reset for an already-clean free block being assigned to an Immix TLAB.
    /// Relies on the free-pool invariant that `obj_start_bitmap`, `mark_bitmap`, and line bitmaps
    /// were already cleared when the block was reclaimed from Immix (and untouched by LOS reuse).
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    pub fn reset_for_immix_alloc(&self) {
        self.generation.store(GEN_YOUNG, Ordering::Relaxed);
        self.age.store(0, Ordering::Relaxed);
        self.has_drop_objects.store(false, Ordering::Relaxed);
        self.charged_bytes.store(0, Ordering::Relaxed);
        self.object_count.store(0, Ordering::Relaxed);
        self.sweep_cycle_id.store(0, Ordering::Relaxed);
        self.los_marked_cycle_id.store(0, Ordering::Relaxed);
        self.tams_cycle_id.store(0, Ordering::Relaxed);
        self.cycle_live_objects.store(0, Ordering::Relaxed);
        self.cycle_live_bytes.store(0, Ordering::Relaxed);
        self.prev_line_bitmap[0].store(HEADER_LINES_MASK, Ordering::Relaxed);
        self.state.store(BLOCK_STATE_ALLOCATING, Ordering::Release);
    }

    /// Fast scalar-only reset for Arena LOS head blocks (never touches Immix bitmaps or inline cards).
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    pub fn reset_for_los_reuse(&self, state: u8) {
        self.generation.store(GEN_YOUNG, Ordering::Relaxed);
        self.age.store(0, Ordering::Relaxed);
        self.has_drop_objects.store(false, Ordering::Relaxed);
        self.charged_bytes.store(0, Ordering::Relaxed);
        self.object_count.store(0, Ordering::Relaxed);
        self.sweep_cycle_id.store(0, Ordering::Relaxed);
        self.los_marked_cycle_id.store(0, Ordering::Relaxed);
        self.tams_cycle_id.store(0, Ordering::Relaxed);
        self.state.store(state, Ordering::Release);
    }

    /// Drops the lazily allocated `DropList`, if any. Must only run on arena teardown.
    pub(crate) fn free_drop_list(&self) {
        let ptr = self.drop_list.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !ptr.is_null() {
            // SAFETY: `ptr` was allocated via `Box::into_raw` in `register_drop_entry`.
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
    }

    /// Returns the payload start pointer (`block_base + BLOCK_HEADER_SIZE`).
    #[inline]
    #[must_use]
    pub const fn payload_start(block: *mut Self) -> *mut u8 {
        // SAFETY: every block is `BLOCK_SIZE` bytes; `BLOCK_HEADER_SIZE < BLOCK_SIZE`.
        unsafe { block.cast::<u8>().add(BLOCK_HEADER_SIZE) }
    }

    /// Returns the payload end pointer (`block_base + BLOCK_SIZE`).
    #[inline]
    #[must_use]
    pub const fn payload_end(block: *mut Self) -> *mut u8 {
        // SAFETY: every block is `BLOCK_SIZE` bytes.
        unsafe { block.cast::<u8>().add(BLOCK_SIZE) }
    }

    /// Recovers the enclosing 64 KiB-aligned [`BlockHeader`] from any interior pointer
    /// while preserving Rust strict provenance.
    ///
    /// # Safety
    /// `ptr` must point inside a valid 64 KiB-aligned Immix block (or first block of an arena LOS span).
    #[inline]
    #[must_use]
    pub unsafe fn from_interior_ptr(ptr: *mut u8) -> *mut Self {
        ptr.map_addr(|addr| addr & !BLOCK_MASK).cast::<Self>()
    }

    /// Records a valid object start at byte `offset` (`BLOCK_HEADER_SIZE <= offset < BLOCK_SIZE`).
    #[inline]
    pub fn set_object_start(&self, offset: usize) {
        let granule = offset >> crate::header::GRANULE_SHIFT;
        let word_idx = granule >> 6;
        let bit = 1u64 << (granule & 63);
        if let Some(word) = self.obj_start_bitmap.get(word_idx)
            && (word.load(Ordering::Relaxed) & bit) == 0
        {
            word.fetch_or(bit, Ordering::Release);
        }
    }

    /// Clears a recorded object start at byte `offset`.
    #[inline]
    pub fn clear_object_start(&self, offset: usize) {
        let granule = offset >> crate::header::GRANULE_SHIFT;
        let word_idx = granule >> 6;
        let bit = 1u64 << (granule & 63);
        if let Some(word) = self.obj_start_bitmap.get(word_idx) {
            word.fetch_and(!bit, Ordering::Release);
        }
    }

    /// Checks whether byte `offset` is a recorded object start in this block.
    #[inline]
    #[must_use]
    pub fn is_object_start(&self, offset: usize) -> bool {
        if !(BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) || (offset & 15) != 0 {
            return false;
        }
        let granule = offset >> crate::header::GRANULE_SHIFT;
        let word_idx = granule >> 6;
        let bit = 1u64 << (granule & 63);
        self.obj_start_bitmap
            .get(word_idx)
            .is_some_and(|word| (word.load(Ordering::Acquire) & bit) != 0)
    }

    /// Marks the Immix lines spanned by an object at byte `offset` of `size` bytes
    /// inside `curr_line_bitmap` (never mutating `prev_line_bitmap` read by TLAB hole scans).
    #[inline]
    pub fn mark_lines(&self, offset: usize, size: usize) {
        if size == 0 || offset >= BLOCK_SIZE {
            return;
        }
        let start_line = (offset >> LINE_SHIFT).max(FIRST_USABLE_LINE);
        let end_byte = offset
            .saturating_add(size)
            .saturating_sub(1)
            .min(BLOCK_SIZE - 1);
        let end_line = (end_byte >> LINE_SHIFT).min(LINES_PER_BLOCK - 1);
        for line_idx in start_line..=end_line {
            let word_idx = line_idx >> 6;
            let bit = 1u64 << (line_idx & 63);
            if let Some(slot) = self.curr_line_bitmap.get(word_idx)
                && (slot.load(Ordering::Relaxed) & bit) == 0
            {
                slot.fetch_or(bit, Ordering::Relaxed);
            }
        }
    }

    /// Atomically marks the 16-byte granule at `offset` in `mark_bitmap`.
    /// Returns `true` if this call won the `0 -> 1` transition.
    #[inline]
    pub fn try_mark_granule(&self, offset: usize) -> bool {
        let granule = offset >> crate::header::GRANULE_SHIFT;
        let word_idx = granule >> 6;
        let bit = 1u64 << (granule & 63);
        let Some(word) = self.mark_bitmap.get(word_idx) else {
            return false;
        };
        if (word.load(Ordering::Relaxed) & bit) != 0 {
            return false;
        }
        (word.fetch_or(bit, Ordering::AcqRel) & bit) == 0
    }

    /// Returns `true` if the 16-byte granule at `offset` is marked in `mark_bitmap`.
    #[inline]
    #[must_use]
    pub fn is_granule_marked(&self, offset: usize) -> bool {
        let granule = offset >> crate::header::GRANULE_SHIFT;
        let word_idx = granule >> 6;
        let bit = 1u64 << (granule & 63);
        self.mark_bitmap
            .get(word_idx)
            .is_some_and(|word| (word.load(Ordering::Acquire) & bit) != 0)
    }

    /// Clears `mark_bitmap` before a new GC cycle begins (zero contention with mutators).
    #[inline]
    pub fn clear_mark_bitmap(&self) {
        for word in &self.mark_bitmap {
            if word.load(Ordering::Relaxed) != 0 {
                word.store(0, Ordering::Relaxed);
            }
        }
    }

    /// Resets per-cycle mark bitmap, live tallies, and `curr_line_bitmap` before marking begins
    /// on a block participating in `cycle_id`'s sweep.
    #[inline]
    pub fn prepare_for_cycle(&self, cycle_id: u32) {
        self.clear_mark_bitmap();
        self.tams_cycle_id.store(0, Ordering::Relaxed);
        self.cycle_live_objects.store(0, Ordering::Relaxed);
        self.cycle_live_bytes.store(0, Ordering::Relaxed);
        for word in &self.curr_line_bitmap {
            word.store(0, Ordering::Relaxed);
        }
        self.sweep_cycle_id.store(cycle_id, Ordering::Release);
    }

    /// Publishes `curr_line_bitmap` into `prev_line_bitmap` at sweep completion (keeping
    /// header lines `0..FIRST_USABLE_LINE` permanently marked) before making the block recyclable.
    #[inline]
    pub fn publish_swept_lines(&self) {
        for idx in 0..4 {
            let mut bits = self
                .curr_line_bitmap
                .get(idx)
                .map_or(0, |w| w.load(Ordering::Acquire));
            if idx == 0 {
                bits |= HEADER_LINES_MASK;
            }
            if let Some(dst) = self.prev_line_bitmap.get(idx) {
                dst.store(bits, Ordering::Release);
            }
        }
    }

    /// Tallies one marked surviving object of `charged_bytes` in this block.
    #[inline]
    pub fn record_marked_object(&self, charged_bytes: usize) {
        self.cycle_live_objects.fetch_add(1, Ordering::Relaxed);
        self.cycle_live_bytes
            .fetch_add(charged_bytes, Ordering::Relaxed);
    }

    /// Marks the inline card containing `offset` dirty (used on Wasm32/Miri).
    #[inline]
    pub fn mark_inline_card(&self, offset: usize) {
        let card = (offset & BLOCK_MASK) >> CARD_SHIFT;
        if let Some(slot) = self.cards.get(card)
            && slot.load(Ordering::Relaxed) != CARD_DIRTY
        {
            slot.store(CARD_DIRTY, Ordering::Release);
        }
    }

    /// Registers an object with drop/finalize/handle-cleanup needs in this block's lazy `DropList`.
    pub(crate) fn register_drop_entry(&self, entry: DropEntry) {
        let mut ptr = self.drop_list.load(Ordering::Acquire);
        if ptr.is_null() {
            let fresh = Box::into_raw(Box::new(DropList::default()));
            match self.drop_list.compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => ptr = fresh,
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe {
                        drop(Box::from_raw(fresh));
                    }
                    ptr = existing;
                }
            }
        }
        self.has_drop_objects.store(true, Ordering::Release);
        // SAFETY: `ptr` remains live until arena drop.
        let list = unsafe { &*ptr };
        list.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(entry);
    }

    /// Finds the next contiguous hole of free lines in `prev_line_bitmap` starting at or after
    /// `from_line`. Returns `(start_line, end_line_exclusive)` if a free hole exists.
    #[inline]
    #[must_use]
    pub fn next_free_hole(&self, from_line: usize) -> Option<(usize, usize)> {
        let mut idx = from_line.max(FIRST_USABLE_LINE);
        let is_live = |line: usize| -> bool {
            let word = self
                .prev_line_bitmap
                .get(line >> 6)
                .map_or(u64::MAX, |w| w.load(Ordering::Acquire));
            (word & (1u64 << (line & 63))) != 0
        };
        while idx < LINES_PER_BLOCK {
            if !is_live(idx) {
                let start = idx;
                idx += 1;
                while idx < LINES_PER_BLOCK && !is_live(idx) {
                    idx += 1;
                }
                return Some((start, idx));
            }
            idx += 1;
        }
        None
    }

    /// Counts usable lines (`FIRST_USABLE_LINE..LINES_PER_BLOCK`) marked in `curr_line_bitmap`.
    #[must_use]
    pub fn count_live_lines(&self) -> usize {
        let w0 = self.curr_line_bitmap[0].load(Ordering::Acquire) & !HEADER_LINES_MASK;
        let w1 = self.curr_line_bitmap[1].load(Ordering::Acquire);
        let w2 = self.curr_line_bitmap[2].load(Ordering::Acquire);
        let w3 = self.curr_line_bitmap[3].load(Ordering::Acquire);
        (w0.count_ones() + w1.count_ones() + w2.count_ones() + w3.count_ones()) as usize
    }

    /// Calls `visitor(header_ptr)` for every recorded object start in `card_idx` (`0..128`),
    /// plus the last object starting in an earlier card if it may span into `card_idx`.
    ///
    /// # Safety
    /// `block` must point to a valid live Immix block whose `obj_start_bitmap` contains
    /// only initialized `ObjectHeader` starts.
    pub unsafe fn visit_objects_in_card(
        block: *mut Self,
        card_idx: usize,
        mut visitor: impl FnMut(*mut ObjectHeader),
    ) {
        if card_idx >= CARDS_PER_BLOCK {
            return;
        }
        // SAFETY: caller guarantees `block` is valid.
        let hdr = unsafe { &*block };
        let base_u8 = block.cast::<u8>();
        // Each card is 512 B = 32 granules = half of one u64 word in `obj_start_bitmap`.
        let word_idx = card_idx >> 1;
        let is_upper_half = (card_idx & 1) != 0;

        // First, find the nearest object starting *before* this card in case it spans into it.
        if card_idx > 0 {
            let mut prev_obj: Option<usize> = None;
            if is_upper_half {
                let low = hdr
                    .obj_start_bitmap
                    .get(word_idx)
                    .map_or(0, |w| w.load(Ordering::Acquire) & 0xFFFF_FFFF);
                if low != 0 {
                    let bit = 63 - low.leading_zeros() as usize;
                    prev_obj = Some((word_idx * 64 + bit) << crate::header::GRANULE_SHIFT);
                }
            }
            if prev_obj.is_none() {
                let mut w_idx = word_idx;
                while w_idx > 0 {
                    w_idx -= 1;
                    let w = hdr
                        .obj_start_bitmap
                        .get(w_idx)
                        .map_or(0, |slot| slot.load(Ordering::Acquire));
                    if w != 0 {
                        let bit = 63 - w.leading_zeros() as usize;
                        prev_obj = Some((w_idx * 64 + bit) << crate::header::GRANULE_SHIFT);
                        break;
                    }
                }
            }
            if let Some(offset) = prev_obj
                && (BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset)
            {
                // SAFETY: offset comes from `obj_start_bitmap` inside this valid block.
                visitor(unsafe { base_u8.add(offset).cast::<ObjectHeader>() });
            }
        }

        // Now visit every object starting inside this 512-byte card.
        let raw_word = hdr
            .obj_start_bitmap
            .get(word_idx)
            .map_or(0, |w| w.load(Ordering::Acquire));
        let mut mask = if is_upper_half {
            raw_word >> 32
        } else {
            raw_word & 0xFFFF_FFFF
        };
        let card_base_granule = card_idx * 32;
        while mask != 0 {
            let tz = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let offset = (card_base_granule + tz) << crate::header::GRANULE_SHIFT;
            if (BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                // SAFETY: offset comes from `obj_start_bitmap` inside this valid block.
                visitor(unsafe { base_u8.add(offset).cast::<ObjectHeader>() });
            }
        }
    }
}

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
    pub born_cycle_id: u32,
    pub tams_cycle_id: u32,
    pub marked_cycle_id: AtomicU32,
    pub dirty_card: AtomicBool,
}

// SAFETY: heap-owned raw pointer synchronized by collector lock/sweep.
unsafe impl Send for ExternalLosEntry {}
// SAFETY: guarded by `Mutex` in `Arena`.
unsafe impl Sync for ExternalLosEntry {}

/// State of the contiguous virtual-memory arena on 64-bit Unix (non-Miri).
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
struct ContiguousState {
    /// 64 KiB-aligned base pointer of the `mmap` reservation.
    base: NonNull<u8>,
    /// Total reserved bytes (`num_blocks * BLOCK_SIZE`).
    reserved_bytes: usize,
    /// Total 64 KiB blocks in the reservation.
    num_blocks: usize,
    /// Dense flat card table (`reserved_bytes / CARD_SIZE` bytes).
    card_table: Box<[AtomicU8]>,
    /// Biased pointer `card_table.as_ptr().wrapping_sub(base_addr >> CARD_SHIFT)` for 2-insn JIT store.
    card_table_bias: *mut u8,
    /// High-water mark of initialized block indices (`0..initialized_blocks`).
    initialized_blocks: usize,
    /// Fast O(1) LIFO cache of single free blocks (payload may contain stale non-zero bytes).
    free_singles: Vec<usize>,
    /// Fast O(1) LIFO cache of single free blocks whose payload (`BLOCK_HEADER_SIZE..BLOCK_SIZE`)
    /// is guaranteed 100% zeroed by concurrent GC pre-zeroing.
    free_singles_zeroed: Vec<usize>,
    /// Coalesced free multi-block spans (`start_block -> span_len`).
    free_spans: BTreeMap<usize, usize>,
    /// Active single/small Immix blocks currently in use (full/recyclable/allocating).
    active_blocks: Vec<usize>,
    /// Active arena LOS spans (`start_block`, `span_blocks`, `charged_bytes`).
    active_los_spans: Vec<ArenaLosSpan>,
}

/// Active Large Object Space span living inside the contiguous `mmap` arena.
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ArenaLosSpan {
    pub start_block: usize,
    pub span_blocks: usize,
    pub charged_bytes: usize,
    pub born_cycle_id: u32,
}

#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
// SAFETY: arena base pointer and card table are owned exclusively by `ContiguousState` under mutex.
unsafe impl Send for ContiguousState {}
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
// SAFETY: synchronized by mutex in `Arena`.
unsafe impl Sync for ContiguousState {}

#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
impl Drop for ContiguousState {
    fn drop(&mut self) {
        // Free any lazy `DropList`s attached to initialized blocks before unmapping.
        // Skip continuation blocks of currently active multi-block LOS spans because their
        // bytes hold live LOS payload data rather than a `BlockHeader`.
        for idx in 0..self.initialized_blocks {
            let is_los_cont = self
                .active_los_spans
                .iter()
                .any(|span| idx > span.start_block && idx < span.start_block + span.span_blocks);
            if is_los_cont {
                continue;
            }
            // SAFETY: `idx < num_blocks` within our `mmap` reservation and holds a valid BlockHeader.
            let blk = unsafe {
                self.base
                    .as_ptr()
                    .add(idx * BLOCK_SIZE)
                    .cast::<BlockHeader>()
            };
            // SAFETY: block `idx` was initialized before `initialized_blocks` advanced.
            unsafe {
                (&*blk).free_drop_list();
            }
        }
        // SAFETY: `self.base` and `self.reserved_bytes` came from our `mmap` allocation.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.reserved_bytes);
        }
    }
}

/// Slab-allocated Immix blocks used on 32-bit targets, Miri, and non-Unix platforms.
#[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
#[expect(clippy::struct_field_names, reason = "explicit block pool roles")]
struct SlabState {
    all_blocks: Vec<NonNull<BlockHeader>>,
    free_blocks: Vec<NonNull<BlockHeader>>,
    /// Active 64 KiB-aligned Immix slab blocks keyed by base address for O(1) lookup.
    active_blocks: HashMap<usize, NonNull<BlockHeader>>,
}

#[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
// SAFETY: heap-owned aligned blocks synchronized by mutex.
unsafe impl Send for SlabState {}
#[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
// SAFETY: synchronized by mutex in `Arena`.
unsafe impl Sync for SlabState {}

#[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
impl Drop for SlabState {
    fn drop(&mut self) {
        let Ok(layout) = Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE) else {
            return;
        };
        for block in &self.all_blocks {
            // SAFETY: every block in `all_blocks` was initialized and allocated with `layout`.
            unsafe {
                block.as_ref().free_drop_list();
                dealloc(block.as_ptr().cast(), layout);
            }
        }
    }
}

/// Managed heap arena backing Immix blocks, coalescing LOS spans, card table, and external LOS.
#[cfg_attr(
    all(unix, target_pointer_width = "64", not(miri)),
    expect(
        clippy::struct_field_names,
        reason = "arena_base and arena_end clearly distinguish contiguous VA bounds"
    )
)]
pub struct Arena {
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    contiguous: Mutex<ContiguousState>,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    arena_ptr: NonNull<u8>,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    arena_base: usize,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    arena_end: usize,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    initialized_blocks: AtomicUsize,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    card_table_ptr: *mut AtomicU8,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    card_table_len: usize,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    card_table_bias: *mut u8,
    #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
    slabs: Mutex<SlabState>,
    /// Recyclable Immix blocks ready for hole-allocation TLABs.
    recyclable_blocks: Mutex<Vec<*mut BlockHeader>>,
    /// External LOS allocations (Wasm32, Miri, over-aligned Rust types, or huge overflows).
    pub(crate) external_los: Mutex<Vec<ExternalLosEntry>>,
    /// Configured logical heap ceiling in bytes.
    max_heap_bytes: usize,
    /// Number of currently committed/active 64 KiB blocks.
    committed_blocks: AtomicUsize,
}

// SAFETY: `Arena` owns its memory mappings/slabs and synchronizes all structural mutations.
unsafe impl Send for Arena {}
// SAFETY: all interior mutation is atomic or guarded by `Mutex`.
unsafe impl Sync for Arena {}

impl std::fmt::Debug for Arena {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Arena")
            .field("max_heap_bytes", &self.max_heap_bytes)
            .field(
                "committed_blocks",
                &self.committed_blocks.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

/// Reserve a 64 KiB-aligned contiguous virtual memory region on Unix via `mmap`.
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
fn mmap_aligned_arena(bytes: usize) -> Result<NonNull<u8>> {
    let total = bytes.checked_add(BLOCK_SIZE).ok_or(Error::OutOfMemory)?;
    let flags = {
        #[cfg(target_os = "linux")]
        {
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE
        }
        #[cfg(not(target_os = "linux"))]
        {
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS
        }
    };
    // SAFETY: anonymous private mapping with read/write permissions.
    let raw = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            total,
            libc::PROT_READ | libc::PROT_WRITE,
            flags,
            -1,
            0,
        )
    };
    if raw == libc::MAP_FAILED || raw.is_null() {
        return Err(Error::OutOfMemory);
    }
    let raw_addr = raw as usize;
    let aligned_addr = (raw_addr + BLOCK_MASK) & !BLOCK_MASK;
    let prefix = aligned_addr - raw_addr;
    if prefix > 0 {
        // SAFETY: unmap unaligned leading pages outside our aligned arena.
        unsafe {
            libc::munmap(raw, prefix);
        }
    }
    let suffix = total - prefix - bytes;
    if suffix > 0 {
        // SAFETY: unmap unaligned trailing pages outside our aligned arena.
        unsafe {
            libc::munmap(raw.cast::<u8>().add(prefix + bytes).cast(), suffix);
        }
    }
    let aligned_ptr = raw.cast::<u8>().wrapping_add(prefix);
    NonNull::new(aligned_ptr).ok_or(Error::OutOfMemory)
}

/// Computes virtual reservation size on Native 64-bit without committing physical RSS.
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
fn choose_reservation_bytes(max_heap_bytes: usize) -> usize {
    const MIN_RESERVE: usize = 8 * 1024 * 1024; // 8 MiB minimum VA
    const UNBOUNDED_RESERVE: usize = 2 * 1024 * 1024 * 1024; // 2 GiB VA for unbounded test heaps
    const MAX_RESERVE: usize = 8 * 1024 * 1024 * 1024; // 8 GiB cap per arena
    if max_heap_bytes == usize::MAX || max_heap_bytes > MAX_RESERVE / 2 {
        UNBOUNDED_RESERVE
    } else {
        // Give 2x VA headroom over max_heap_bytes (minimum 8 MiB) so block alignment and
        // concurrent sweep/recyclable pools never fragment VA while RSS stays strictly bounded.
        let target = max_heap_bytes
            .saturating_mul(2)
            .saturating_add(4 * 1024 * 1024)
            .clamp(MIN_RESERVE, MAX_RESERVE);
        (target + BLOCK_MASK) & !BLOCK_MASK
    }
}

impl Arena {
    /// Creates a new Immix + LOS arena sized for `max_heap_bytes`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if OS virtual reservation fails.
    pub fn new(max_heap_bytes: usize) -> Result<Self> {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let reserved_bytes = choose_reservation_bytes(max_heap_bytes);
            let num_blocks = reserved_bytes / BLOCK_SIZE;
            let base = mmap_aligned_arena(reserved_bytes)?;
            let card_count = reserved_bytes / CARD_SIZE;
            let card_table: Box<[AtomicU8]> = std::iter::repeat_with(|| AtomicU8::new(CARD_CLEAN))
                .take(card_count)
                .collect();
            let base_addr = base.as_ptr() as usize;
            let card_table_ptr = card_table.as_ptr().cast_mut();
            let card_table_bias = card_table_ptr
                .cast::<u8>()
                .wrapping_sub(base_addr >> CARD_SHIFT);
            let mut free_spans = BTreeMap::new();
            free_spans.insert(0, num_blocks);
            let state = ContiguousState {
                base,
                reserved_bytes,
                num_blocks,
                card_table,
                card_table_bias,
                initialized_blocks: 0,
                free_singles: Vec::new(),
                free_singles_zeroed: Vec::new(),
                free_spans,
                active_blocks: Vec::new(),
                active_los_spans: Vec::new(),
            };
            Ok(Self {
                contiguous: Mutex::new(state),
                arena_ptr: base,
                arena_base: base_addr,
                arena_end: base_addr + reserved_bytes,
                initialized_blocks: AtomicUsize::new(0),
                card_table_ptr,
                card_table_len: card_count,
                card_table_bias,
                recyclable_blocks: Mutex::new(Vec::new()),
                external_los: Mutex::new(Vec::new()),
                max_heap_bytes,
                committed_blocks: AtomicUsize::new(0),
            })
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            Ok(Self {
                slabs: Mutex::new(SlabState {
                    all_blocks: Vec::new(),
                    free_blocks: Vec::new(),
                    active_blocks: HashMap::new(),
                }),
                recyclable_blocks: Mutex::new(Vec::new()),
                external_los: Mutex::new(Vec::new()),
                max_heap_bytes,
                committed_blocks: AtomicUsize::new(0),
            })
        }
    }

    /// Configured maximum logical heap bytes.
    #[inline]
    #[must_use]
    pub const fn max_heap_bytes(&self) -> usize {
        self.max_heap_bytes
    }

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

    /// Returns `(arena_base, arena_end)` on 64-bit Unix, or `(0, 0)` on slab targets.
    #[inline]
    #[must_use]
    pub const fn address_range(&self) -> (usize, usize) {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            (self.arena_base, self.arena_end)
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            (0, 0)
        }
    }

    /// Returns true if `addr` lies inside the contiguous `mmap` arena.
    #[inline]
    #[must_use]
    pub const fn contains_contiguous(&self, addr: usize) -> bool {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            addr >= self.arena_base && addr < self.arena_end
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let _ = addr;
            false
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
                    // SAFETY: `idx < self.card_table_len` within owned `card_table`.
                    let card = unsafe { &*self.card_table_ptr.add(idx) };
                    if card.load(Ordering::Relaxed) != CARD_DIRTY {
                        card.store(CARD_DIRTY, Ordering::Release);
                    }
                    return;
                }
            }
            let _ = header_ptr;
            // External LOS fallback card mark.
            self.mark_external_los_card(header_ptr);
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
            self.mark_external_los_card(header_ptr);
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
                    (&*block).mark_inline_card(card_idx << CARD_SHIFT);
                }
            }
        }
    }

    pub(crate) fn mark_external_los_card(&self, header_ptr: *mut ObjectHeader) {
        let guard = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in guard.iter() {
            if entry.header == header_ptr {
                entry.dirty_card.store(true, Ordering::Release);
                return;
            }
        }
    }

    /// Marks a single card index (`0..CARDS_PER_BLOCK`) dirty inside `block`.
    ///
    /// # Safety
    /// `block` must point to a valid live [`BlockHeader`] belonging to this arena.
    #[cfg_attr(
        not(all(unix, target_pointer_width = "64", not(miri))),
        expect(
            clippy::unused_self,
            reason = "contiguous arenas use self.card_table_ptr while slabs use inline block cards"
        )
    )]
    pub(crate) unsafe fn mark_card_index_dirty(&self, block: *mut BlockHeader, card_idx: usize) {
        if card_idx >= CARDS_PER_BLOCK {
            return;
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            // SAFETY: `block` is a valid block inside the contiguous arena.
            let start_block = unsafe { (&*block).block_index as usize };
            let idx = start_block * CARDS_PER_BLOCK + card_idx;
            if idx < self.card_table_len {
                // SAFETY: `idx < self.card_table_len`.
                let slot = unsafe { &*self.card_table_ptr.add(idx) };
                slot.store(CARD_DIRTY, Ordering::Release);
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            // SAFETY: `block` is a valid slab block.
            let hdr = unsafe { &*block };
            if let Some(slot) = hdr.cards.get(card_idx) {
                slot.store(CARD_DIRTY, Ordering::Release);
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
        // SAFETY: `block` is a valid block inside the contiguous arena.
        let start_block = unsafe { (&*block).block_index as usize };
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
    fn clear_span_cards(&self, start_block: usize, span_blocks: usize) {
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

    /// Returns the number of currently active/committed 64 KiB arena blocks (Immix + LOS).
    #[inline]
    #[must_use]
    pub fn committed_blocks(&self) -> usize {
        self.committed_blocks.load(Ordering::Relaxed)
    }

    /// Acquires a fresh empty 64 KiB Immix block for a TLAB (state = `BLOCK_STATE_ALLOCATING`),
    /// stamping `tams_cycle_id` for sound post-`RootScan` G1-TAMS black allocation.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if the arena has no free block available.
    #[expect(
        clippy::too_many_lines,
        reason = "contains both contiguous Unix and slab block acquisition paths"
    )]
    pub fn acquire_empty_block(&self, tams_cycle_id: u32) -> Result<*mut BlockHeader> {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let mut state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let block_idx = if let Some(idx) = state.free_singles.pop() {
                idx
            } else if let Some(idx) = state.free_singles_zeroed.pop() {
                idx
            } else {
                let Some((&start, &len)) = state.free_spans.iter().next() else {
                    return Err(Error::OutOfMemory);
                };
                state.free_spans.remove(&start);
                if len > 1 {
                    state.free_spans.insert(start + 1, len - 1);
                }
                start
            };
            // SAFETY: `block_idx < state.num_blocks` within our `mmap` arena.
            let ptr = unsafe {
                state
                    .base
                    .as_ptr()
                    .add(block_idx * BLOCK_SIZE)
                    .cast::<BlockHeader>()
            };
            if block_idx >= state.initialized_blocks {
                // Ensure contiguous initialization water-mark stays accurate on teardown.
                for idx in state.initialized_blocks..=block_idx {
                    // SAFETY: `idx < state.num_blocks`.
                    let init_ptr = unsafe {
                        state
                            .base
                            .as_ptr()
                            .add(idx * BLOCK_SIZE)
                            .cast::<BlockHeader>()
                    };
                    let st = if idx == block_idx {
                        BLOCK_STATE_ALLOCATING
                    } else {
                        BLOCK_STATE_FREE
                    };
                    // SAFETY: freshly touched zeroed mmap page; exclusive under mutex.
                    unsafe {
                        (&mut *init_ptr).init(u32::try_from(idx).unwrap_or(u32::MAX), 1, st);
                    }
                }
                state.initialized_blocks = block_idx + 1;
                self.initialized_blocks
                    .store(state.initialized_blocks, Ordering::Release);
            } else {
                // SAFETY: previously initialized block owned exclusively by free pool;
                // bitmaps were already zeroed on Immix reclaim (or untouched by LOS reuse).
                unsafe {
                    (&mut *ptr).span_blocks = 1;
                    (&*ptr).reset_for_immix_alloc();
                }
            }
            // Immix TLAB allocations may write anywhere in `BLOCK_HEADER_SIZE..BLOCK_SIZE`.
            // Stamp post-RootScan `tams_cycle_id` so objects allocated in this fresh block after
            // RootScan completed are implicitly black for the active cycle.
            // SAFETY: exclusive ownership of `ptr`.
            unsafe {
                (&*ptr)
                    .tams_cycle_id
                    .store(tams_cycle_id, Ordering::Release);
                (&*ptr).dirty_payload_end.store(
                    u32::try_from(USABLE_BLOCK_BYTES).unwrap_or(u32::MAX),
                    Ordering::Relaxed,
                );
            }
            // Reset this block's cards in the dense card table to CLEAN in one bulk memset.
            let first_card = block_idx * CARDS_PER_BLOCK;
            if first_card + CARDS_PER_BLOCK <= state.card_table.len() {
                // SAFETY: exclusive ownership of free block's card slice under `&mut state`.
                unsafe {
                    std::ptr::write_bytes(
                        state.card_table.as_mut_ptr().add(first_card).cast::<u8>(),
                        CARD_CLEAN,
                        CARDS_PER_BLOCK,
                    );
                }
            }
            state.active_blocks.push(block_idx);
            self.committed_blocks.fetch_add(1, Ordering::Relaxed);
            Ok(ptr)
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let mut state = self
                .slabs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(block) = state.free_blocks.pop() {
                // SAFETY: block owned exclusively by free list.
                unsafe {
                    block.as_ref().reset_for_reuse(BLOCK_STATE_ALLOCATING, 1);
                    block
                        .as_ref()
                        .tams_cycle_id
                        .store(tams_cycle_id, Ordering::Release);
                }
                state.active_blocks.insert(block.as_ptr() as usize, block);
                self.committed_blocks.fetch_add(1, Ordering::Relaxed);
                return Ok(block.as_ptr());
            }
            let layout =
                Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE).map_err(|_| Error::OutOfMemory)?;
            // SAFETY: non-zero aligned layout.
            let raw = unsafe { alloc_zeroed(layout) };
            let ptr = NonNull::new(raw.cast::<BlockHeader>()).ok_or(Error::OutOfMemory)?;
            // SAFETY: freshly allocated zeroed block, exclusively owned here.
            unsafe {
                (&mut *ptr.as_ptr()).init(u32::MAX, 1, BLOCK_STATE_ALLOCATING);
                (&*ptr.as_ptr())
                    .tams_cycle_id
                    .store(tams_cycle_id, Ordering::Release);
            }
            state.all_blocks.push(ptr);
            state.active_blocks.insert(ptr.as_ptr() as usize, ptr);
            self.committed_blocks.fetch_add(1, Ordering::Relaxed);
            Ok(ptr.as_ptr())
        }
    }

    /// Acquires a recyclable Immix block (with free-line holes), if one is available.
    #[must_use]
    pub fn acquire_recyclable_block(&self) -> Option<*mut BlockHeader> {
        let mut list = self
            .recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let blk = list.pop()?;
        // SAFETY: block was exclusively stored in recyclable pool.
        unsafe {
            (&*blk)
                .state
                .store(BLOCK_STATE_ALLOCATING, Ordering::Release);
        }
        Some(blk)
    }

    /// Pushes a recyclable block onto the recyclable pool during sweep.
    pub(crate) fn push_recyclable_block(&self, block: *mut BlockHeader) {
        // SAFETY: block owned by collector during sweep.
        unsafe {
            (&*block)
                .state
                .store(BLOCK_STATE_RECYCLABLE, Ordering::Release);
        }
        self.recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(block);
    }

    /// Allocates a Large Object (`total_size > MAX_IMMIX_OBJECT_SIZE` or over-aligned).
    ///
    /// On 64-bit Unix, fits the object into a coalesced multi-block span inside the
    /// contiguous `mmap` arena (zero syscalls!) whenever `align <= 16` and space permits,
    /// falling back to external `std::alloc` otherwise.
    ///
    /// Returns `(header_ptr, is_external_los, already_zeroed)`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] on allocation failure.
    pub fn allocate_large(
        &self,
        total_size: usize,
        align: usize,
        charged_bytes: usize,
        born_cycle_id: u32,
        tams_cycle_id: u32,
    ) -> Result<(*mut ObjectHeader, bool, bool)> {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        if align <= HEADER_SIZE {
            let aligned_obj = align_granule(total_size);
            let needed_bytes = BLOCK_HEADER_SIZE
                .checked_add(aligned_obj)
                .ok_or(Error::OutOfMemory)?;
            let span_blocks = needed_bytes.div_ceil(BLOCK_SIZE);
            if let Some((header, already_zeroed)) = self.try_alloc_arena_span(
                span_blocks,
                aligned_obj,
                charged_bytes,
                born_cycle_id,
                tams_cycle_id,
            ) {
                return Ok((header, false, already_zeroed));
            }
        }
        // External LOS path (Wasm32, Miri, over-aligned Rust types, or huge fallback).
        let eff_align = align.max(HEADER_SIZE);
        // Place ObjectHeader immediately preceding the aligned payload.
        let payload_offset = HEADER_SIZE.max(eff_align);
        let payload_size = total_size.saturating_sub(HEADER_SIZE);
        let alloc_bytes = payload_offset
            .checked_add(align_granule(payload_size.max(HEADER_SIZE)))
            .ok_or(Error::OutOfMemory)?;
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
            generation: GEN_YOUNG,
            age: 0,
            born_cycle_id,
            tams_cycle_id,
            marked_cycle_id: AtomicU32::new(0),
            dirty_card: AtomicBool::new(false),
        };
        self.external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(entry);
        Ok((header, true, true))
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
        born_cycle_id: u32,
        tams_cycle_id: u32,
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
                for idx in singles {
                    coalesce_free_span(&mut state.free_spans, idx, 1);
                }
                let zeroed = std::mem::take(&mut state.free_singles_zeroed);
                for idx in zeroed {
                    coalesce_free_span(&mut state.free_spans, idx, 1);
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
        // SAFETY: exclusive ownership of span under mutex.
        unsafe {
            (&mut *head_ptr).span_blocks = u32::try_from(span_blocks).unwrap_or(u32::MAX);
            (&*head_ptr).reset_for_los_reuse(BLOCK_STATE_LARGE);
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
            (&*head_ptr).object_count.store(1, Ordering::Relaxed);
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

    /// Snapshots all currently active Immix blocks for sweeping or card-scanning.
    #[must_use]
    pub fn snapshot_active_blocks(&self) -> Vec<*mut BlockHeader> {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .active_blocks
                .iter()
                .map(|&idx| {
                    // SAFETY: `idx < state.num_blocks`.
                    unsafe {
                        state
                            .base
                            .as_ptr()
                            .add(idx * BLOCK_SIZE)
                            .cast::<BlockHeader>()
                    }
                })
                .collect()
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let state = self
                .slabs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.active_blocks.values().map(|b| b.as_ptr()).collect()
        }
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    fn max_cached_singles(&self) -> usize {
        if self.max_heap_bytes == usize::MAX {
            512
        } else {
            (self.max_heap_bytes / BLOCK_SIZE).clamp(64, 4096)
        }
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    fn should_decommit_excess(&self, initialized_blocks: usize) -> bool {
        let keep_bytes = if self.max_heap_bytes == usize::MAX {
            64 * 1024 * 1024
        } else {
            self.max_heap_bytes.saturating_mul(2).min(192 * 1024 * 1024)
        };
        initialized_blocks.saturating_mul(BLOCK_SIZE) > keep_bytes
    }

    /// Returns a free Immix block back to the arena's free pool and removes it from `active_blocks`.
    pub(crate) fn reclaim_empty_blocks(&self, freed: &[*mut BlockHeader], decommit_excess: bool) {
        if freed.is_empty() {
            return;
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let mut state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut freed_indices = Vec::with_capacity(freed.len());
            for &blk in freed {
                // SAFETY: `blk` is a valid empty block owned exclusively by sweep.
                let idx = unsafe { (&*blk).block_index as usize };
                // SAFETY: `blk` is empty and exclusively owned.
                unsafe {
                    (&*blk).reset_for_reuse(BLOCK_STATE_FREE, 1);
                }
                self.clear_span_cards(idx, 1);
                freed_indices.push(idx);
            }
            // Remove reclaimed blocks from active_blocks in O(active + freed).
            let mut remove_set: Vec<usize> = freed_indices.clone();
            remove_set.sort_unstable();
            state
                .active_blocks
                .retain(|idx| remove_set.binary_search(idx).is_err());

            // Keep a hot LIFO cache of single blocks for zero-syscall reuse; coalesce excess!
            let max_cached_singles = self.max_cached_singles();
            let do_decommit =
                decommit_excess && self.should_decommit_excess(state.initialized_blocks);
            for idx in freed_indices {
                if state.free_singles.len() < max_cached_singles && !do_decommit {
                    state.free_singles.push(idx);
                } else {
                    if do_decommit {
                        // SAFETY: block is free; advise OS to drop physical pages to lower RSS.
                        unsafe {
                            let ptr = state.base.as_ptr().add(idx * BLOCK_SIZE);
                            if BLOCK_SIZE > 4096 {
                                libc::madvise(
                                    ptr.add(4096).cast(),
                                    BLOCK_SIZE - 4096,
                                    libc::MADV_DONTNEED,
                                );
                            }
                        }
                    }
                    coalesce_free_span(&mut state.free_spans, idx, 1);
                }
            }
            self.committed_blocks
                .fetch_sub(freed.len(), Ordering::Relaxed);
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let _ = decommit_excess;
            let mut state = self
                .slabs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for &blk in freed {
                // SAFETY: `blk` is a valid empty block owned exclusively by sweep.
                unsafe {
                    (&*blk).reset_for_reuse(BLOCK_STATE_FREE, 1);
                }
                if let Some(nn) = NonNull::new(blk) {
                    state.active_blocks.remove(&(blk as usize));
                    state.free_blocks.push(nn);
                }
            }
            self.committed_blocks
                .fetch_sub(freed.len(), Ordering::Relaxed);
        }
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
        if do_decommit && span.span_blocks >= 4 {
            for idx in span.start_block..(span.start_block + span.span_blocks) {
                // SAFETY: within arena mapping.
                unsafe {
                    let ptr = state.base.as_ptr().add(idx * BLOCK_SIZE);
                    libc::madvise(ptr.add(4096).cast(), BLOCK_SIZE - 4096, libc::MADV_DONTNEED);
                }
            }
        }
        if span.span_blocks == 1 && state.free_singles.len() < max_cached_singles && !do_decommit {
            state.free_singles.push(span.start_block);
        } else {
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
        const CLEAN_WORD: u64 = u64::from_ne_bytes([CARD_CLEAN; 8]);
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
            let mut c = 0usize;
            while c + 8 <= CARDS_PER_BLOCK {
                // SAFETY: `first_card + c + 8 <= self.card_table_len`.
                let word = unsafe {
                    u64::from_ne_bytes([
                        (&*self.card_table_ptr.add(first_card + c)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 1)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 2)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 3)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 4)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 5)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 6)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(first_card + c + 7)).load(Ordering::Relaxed),
                    ])
                };
                if word != CLEAN_WORD {
                    self.zero_dirty_card_group(blk_u8, first_card, c);
                }
                c += 8;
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

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    fn zero_dirty_card_group(&self, blk_u8: *mut u8, first_card: usize, base_card: usize) {
        for off in 0..8 {
            let card_in_blk = base_card + off;
            if card_in_blk < FIRST_PAYLOAD_CARD {
                continue;
            }
            // SAFETY: `first_card + card_in_blk < self.card_table_len`.
            let slot = unsafe { &*self.card_table_ptr.add(first_card + card_in_blk) };
            if slot.load(Ordering::Relaxed) != CARD_CLEAN {
                // SAFETY: `card_in_blk` lies in `FIRST_PAYLOAD_CARD..CARDS_PER_BLOCK`.
                unsafe {
                    std::ptr::write_bytes(blk_u8.add(card_in_blk * CARD_SIZE), 0, CARD_SIZE);
                }
                slot.store(CARD_CLEAN, Ordering::Relaxed);
            }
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
        cur_cycle: u32,
        promotion_age: usize,
        types: &crate::header::TypeTable,
    ) -> (usize, usize, usize, Vec<(ArenaLosSpan, *mut ObjectHeader)>) {
        let mut state = self
            .contiguous
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let max_cached_singles = self.max_cached_singles();
        let do_decommit = is_full && self.should_decommit_excess(state.initialized_blocks);

        let mut swept_objs = 0usize;
        let mut swept_bytes = 0usize;
        let mut promoted = 0usize;
        let mut reclaimed_blocks = 0usize;
        let mut deferred_destroy: Vec<(ArenaLosSpan, *mut ObjectHeader)> = Vec::new();
        let mut to_prezero: Vec<(usize, *mut BlockHeader, usize, bool)> = Vec::new();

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
            let marked = blk_ref.los_marked_cycle_id.load(Ordering::Acquire) == cur_cycle;
            if marked {
                if generation == GEN_YOUNG {
                    let next_age = blk_ref
                        .age
                        .fetch_add(1, Ordering::Relaxed)
                        .saturating_add(1);
                    if usize::from(next_age) >= promotion_age {
                        let obj_hdr = BlockHeader::payload_start(blk).cast::<ObjectHeader>();
                        // SAFETY: `obj_hdr` is live.
                        unsafe {
                            (&*obj_hdr).set_old();
                            self.mark_span_cards_dirty(blk, span.span_blocks);
                        }
                        blk_ref.generation.store(GEN_OLD, Ordering::Release);
                        promoted += 1;
                    }
                }
                idx += 1;
            } else {
                let removed = state.active_los_spans.swap_remove(idx);
                let obj_hdr = BlockHeader::payload_start(blk).cast::<ObjectHeader>();
                swept_objs += 1;
                swept_bytes = swept_bytes.saturating_add(removed.charged_bytes);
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
                    );
                }
            }
        }
        drop(state);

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
                let mut state = self
                    .contiguous
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for &(block_idx, _, _, _) in chunk {
                    if state.free_singles_zeroed.len() < max_cached_singles {
                        state.free_singles_zeroed.push(block_idx);
                    } else {
                        coalesce_free_span(&mut state.free_spans, block_idx, 1);
                    }
                }
                drop(state);
                self.committed_blocks
                    .fetch_sub(chunk.len(), Ordering::Relaxed);
            }
        }
        (swept_objs, swept_bytes, promoted, deferred_destroy)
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
        let mut state = self
            .contiguous
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let max_cached_singles = self.max_cached_singles();
        let do_decommit = is_full && self.should_decommit_excess(state.initialized_blocks);
        let mut total_blocks = 0usize;
        for &(span, _) in deferred {
            total_blocks += span.span_blocks;
            self.reclaim_one_los_span_locked(&mut state, span, max_cached_singles, do_decommit);
        }
        self.committed_blocks
            .fetch_sub(total_blocks, Ordering::Relaxed);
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
            const CLEAN_WORD: u64 = u64::from_ne_bytes([CARD_CLEAN; 8]);
            // SAFETY: `block` is a valid block inside the contiguous arena.
            let start_block = unsafe { (&*block).block_index as usize };
            let first_card = start_block * CARDS_PER_BLOCK;
            let count = span_blocks * CARDS_PER_BLOCK;
            let end_card = (first_card + count).min(self.card_table_len);
            let mut c = first_card;
            while c + 8 <= end_card {
                // SAFETY: `c + 8 <= end_card <= self.card_table_len`.
                let word = unsafe {
                    u64::from_ne_bytes([
                        (&*self.card_table_ptr.add(c)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 1)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 2)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 3)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 4)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 5)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 6)).load(Ordering::Relaxed),
                        (&*self.card_table_ptr.add(c + 7)).load(Ordering::Relaxed),
                    ])
                };
                if word != CLEAN_WORD {
                    std::sync::atomic::fence(Ordering::Acquire);
                    for off in 0..8 {
                        // SAFETY: `c + off < end_card <= self.card_table_len`.
                        let slot = unsafe { &*self.card_table_ptr.add(c + off) };
                        if slot.load(Ordering::Relaxed) == CARD_DIRTY {
                            slot.store(CARD_CLEAN, Ordering::Release);
                            if visitor((c + off) - first_card) {
                                slot.store(CARD_DIRTY, Ordering::Release);
                            }
                        }
                    }
                }
                c += 8;
            }
            while c < end_card {
                // SAFETY: `c < self.card_table_len`.
                let slot = unsafe { &*self.card_table_ptr.add(c) };
                if slot.load(Ordering::Acquire) == CARD_DIRTY {
                    slot.store(CARD_CLEAN, Ordering::Release);
                    if visitor(c - first_card) {
                        slot.store(CARD_DIRTY, Ordering::Release);
                    }
                }
                c += 1;
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let _ = span_blocks;
            // SAFETY: `block` is a valid slab block.
            let hdr = unsafe { &*block };
            for (idx, slot) in hdr.cards.iter().enumerate() {
                if slot.load(Ordering::Acquire) == CARD_DIRTY {
                    slot.store(CARD_CLEAN, Ordering::Release);
                    if visitor(idx) {
                        slot.store(CARD_DIRTY, Ordering::Release);
                    }
                }
            }
        }
    }

    /// Atomically marks an external LOS entry with `cycle_id`, returning `true` if newly marked
    /// (and `false` for G1-TAMS newborn entries born during or after `cycle_id`).
    pub(crate) fn try_mark_external_los(&self, header: *mut ObjectHeader, cycle_id: u32) -> bool {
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
    pub(crate) fn is_external_los_live(&self, header: *mut ObjectHeader, cycle_id: u32) -> bool {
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

    /// Validates without dereferencing `header` that `header` currently points to an active,
    /// non-reclaimed object start inside this arena's Immix blocks, arena LOS spans, or external LOS.
    #[must_use]
    pub fn is_active_header(&self, header: *mut ObjectHeader) -> bool {
        if header.is_null() {
            return false;
        }
        let header_addr = header as usize;
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            if header_addr >= self.arena_base && header_addr < self.arena_end {
                let offset_in_arena = header_addr - self.arena_base;
                let block_idx = offset_in_arena >> BLOCK_SHIFT;
                let offset_in_block = offset_in_arena & BLOCK_MASK;
                if block_idx >= self.initialized_blocks.load(Ordering::Acquire) {
                    return false;
                }
                // SAFETY: `block_idx < initialized_blocks` within our immutable `mmap` arena.
                let blk = unsafe {
                    &*self
                        .arena_ptr
                        .as_ptr()
                        .add(block_idx * BLOCK_SIZE)
                        .cast::<BlockHeader>()
                };
                return match blk.state.load(Ordering::Acquire) {
                    BLOCK_STATE_ALLOCATING | BLOCK_STATE_RECYCLABLE | BLOCK_STATE_FULL => {
                        blk.is_object_start(offset_in_block)
                    }
                    BLOCK_STATE_LARGE => offset_in_block == BLOCK_HEADER_SIZE,
                    _ => false,
                };
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let offset = header_addr & BLOCK_MASK;
            if offset >= BLOCK_HEADER_SIZE {
                let block_base = header_addr & !BLOCK_MASK;
                let state = self
                    .slabs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(block) = state.active_blocks.get(&block_base) {
                    // SAFETY: `block` is an active 64 KiB-aligned slab block.
                    return unsafe { block.as_ref().is_object_start(offset) };
                }
            }
        }
        let los = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        los.iter().any(|entry| entry.header == header)
    }

    /// Recovers a valid `*mut ObjectHeader` with original allocation provenance from a
    /// payload address (`usize`), searching active Immix blocks, arena LOS spans, and external LOS.
    ///
    /// Used on cold compatibility boundaries (`GcWeak::new(..., owner_addr)` and
    /// `Gc::from_raw_rooted`) so even Miri `-Zmiri-strict-provenance` passes cleanly.
    #[must_use]
    pub fn header_from_payload_addr(&self, payload_addr: usize) -> Option<*mut ObjectHeader> {
        let header_addr = payload_addr.checked_sub(HEADER_SIZE)?;
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            if header_addr >= self.arena_base && header_addr < self.arena_end {
                let offset = header_addr - self.arena_base;
                // SAFETY: `offset < reserved_bytes` within our immutable contiguous `mmap` arena.
                let ptr = unsafe { self.arena_ptr.as_ptr().add(offset).cast::<ObjectHeader>() };
                return Some(ptr);
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let offset = header_addr & BLOCK_MASK;
            if offset >= BLOCK_HEADER_SIZE {
                let block_base = header_addr & !BLOCK_MASK;
                let state = self
                    .slabs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(block) = state.active_blocks.get(&block_base) {
                    // SAFETY: `offset < BLOCK_SIZE` within this exact slab allocation.
                    let ptr = unsafe {
                        block
                            .as_ptr()
                            .cast::<u8>()
                            .add(offset)
                            .cast::<ObjectHeader>()
                    };
                    return Some(ptr);
                }
            }
        }
        let los = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in los.iter() {
            if entry.header as usize == header_addr {
                return Some(entry.header);
            }
        }
        None
    }

    /// Clears the recyclable blocks queue (called before rebuilding it during sweep).
    pub(crate) fn clear_recyclable_pool(&self) {
        self.recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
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

impl Drop for Arena {
    fn drop(&mut self) {
        let entries: Vec<ExternalLosEntry> = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        for entry in &entries {
            // SAFETY: arena teardown owns all remaining external LOS backing.
            unsafe {
                Self::dealloc_external_los(entry);
            }
        }
    }
}

/// Inserts `(start, len)` into `free_spans`, coalescing with left and right adjacent spans.
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
fn coalesce_free_span(free_spans: &mut BTreeMap<usize, usize>, mut start: usize, mut len: usize) {
    // Check right neighbor.
    if let Some(right_len) = free_spans.remove(&(start + len)) {
        len += right_len;
    }
    // Check left neighbor.
    if let Some((&left_start, &left_len)) = free_spans.range(..start).next_back()
        && left_start + left_len == start
    {
        free_spans.remove(&left_start);
        start = left_start;
        len += left_len;
    }
    free_spans.insert(start, len);
}
