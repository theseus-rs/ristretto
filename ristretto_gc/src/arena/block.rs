#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use super::BLOCK_STATE_ALLOCATING;
use super::{
    BLOCK_HEADER_SIZE, BLOCK_MASK, BLOCK_SIZE, CARD_CLEAN, CARD_DIRTY, CARD_SHIFT, CARDS_PER_BLOCK,
    FIRST_USABLE_LINE, GEN_YOUNG, LINE_SHIFT, LINES_PER_BLOCK,
};
use crate::header::ObjectHeader;
use portable_atomic::AtomicU64;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering};

/// Bitmask of reserved header lines (`0..6`).
const HEADER_LINES_MASK: u64 = (1u64 << FIRST_USABLE_LINE) - 1;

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
    /// True if a `GEN_OLD` block has young objects allocated into its recycled free-line holes.
    pub has_young_allocs: AtomicBool,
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
    /// Exact promoted `GEN_OLD` object count in this block (for O(1) mixed-block young sweeps).
    pub old_object_count: AtomicU32,
    /// Exact promoted `GEN_OLD` charged bytes in this block (for O(1) mixed-block young sweeps).
    pub old_charged_bytes: AtomicUsize,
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
    /// Bitmap of usable lines (`FIRST_USABLE_LINE..LINES_PER_BLOCK`) occupied by promoted
    /// `GEN_OLD` objects (4 × u64 = 256 lines = 32 B). Disjoint from recycled young hole lines.
    pub old_line_bitmap: [AtomicU64; 4],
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
        self.has_young_allocs = AtomicBool::new(false);
        self.sweep_cycle_id = AtomicU32::new(0);
        self.los_marked_cycle_id = AtomicU32::new(0);
        self.tams_cycle_id = AtomicU32::new(0);
        self.dirty_payload_end = AtomicU32::new(0);
        self.charged_bytes = AtomicUsize::new(0);
        self.object_count = AtomicU32::new(0);
        self.old_object_count = AtomicU32::new(0);
        self.old_charged_bytes = AtomicUsize::new(0);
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
        self.old_line_bitmap = [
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
        self.has_young_allocs.store(false, Ordering::Relaxed);
        self.charged_bytes.store(0, Ordering::Relaxed);
        self.object_count.store(0, Ordering::Relaxed);
        self.old_object_count.store(0, Ordering::Relaxed);
        self.old_charged_bytes.store(0, Ordering::Relaxed);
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
        for w in &self.old_line_bitmap {
            w.store(0, Ordering::Relaxed);
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        for card in &self.cards {
            card.store(CARD_CLEAN, Ordering::Relaxed);
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        if self.block_index == u32::MAX {
            for card in &self.cards {
                card.store(CARD_CLEAN, Ordering::Relaxed);
            }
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
        self.has_young_allocs.store(false, Ordering::Relaxed);
        self.charged_bytes.store(0, Ordering::Relaxed);
        self.object_count.store(0, Ordering::Relaxed);
        self.old_object_count.store(0, Ordering::Relaxed);
        self.old_charged_bytes.store(0, Ordering::Relaxed);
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
        self.has_young_allocs.store(false, Ordering::Relaxed);
        self.charged_bytes.store(0, Ordering::Relaxed);
        self.object_count.store(0, Ordering::Relaxed);
        self.old_object_count.store(0, Ordering::Relaxed);
        self.old_charged_bytes.store(0, Ordering::Relaxed);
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
        let lines = [
            self.curr_line_bitmap[0].load(Ordering::Acquire),
            self.curr_line_bitmap[1].load(Ordering::Acquire),
            self.curr_line_bitmap[2].load(Ordering::Acquire),
            self.curr_line_bitmap[3].load(Ordering::Acquire),
        ];
        self.publish_lines_as_prev(lines);
    }

    /// Publishes `lines` into `prev_line_bitmap` (keeping header lines `0..FIRST_USABLE_LINE`
    /// permanently reserved) before making the block recyclable.
    #[inline]
    pub fn publish_lines_as_prev(&self, lines: [u64; 4]) {
        self.prev_line_bitmap[0].store(lines[0] | HEADER_LINES_MASK, Ordering::Release);
        self.prev_line_bitmap[1].store(lines[1], Ordering::Release);
        self.prev_line_bitmap[2].store(lines[2], Ordering::Release);
        self.prev_line_bitmap[3].store(lines[3], Ordering::Release);
    }

    /// Snapshots `curr_line_bitmap` (usable lines only) into `old_line_bitmap`.
    #[inline]
    pub fn copy_curr_to_old_lines(&self) {
        let lines = [
            self.curr_line_bitmap[0].load(Ordering::Acquire) & !HEADER_LINES_MASK,
            self.curr_line_bitmap[1].load(Ordering::Acquire),
            self.curr_line_bitmap[2].load(Ordering::Acquire),
            self.curr_line_bitmap[3].load(Ordering::Acquire),
        ];
        self.store_old_lines(lines);
    }

    /// Loads `old_line_bitmap` (usable lines only).
    #[inline]
    #[must_use]
    pub fn load_old_lines(&self) -> [u64; 4] {
        [
            self.old_line_bitmap[0].load(Ordering::Acquire) & !HEADER_LINES_MASK,
            self.old_line_bitmap[1].load(Ordering::Acquire),
            self.old_line_bitmap[2].load(Ordering::Acquire),
            self.old_line_bitmap[3].load(Ordering::Acquire),
        ]
    }

    /// Stores `lines` (usable lines only) into `old_line_bitmap`.
    #[inline]
    pub fn store_old_lines(&self, lines: [u64; 4]) {
        self.old_line_bitmap[0].store(lines[0] & !HEADER_LINES_MASK, Ordering::Release);
        self.old_line_bitmap[1].store(lines[1], Ordering::Release);
        self.old_line_bitmap[2].store(lines[2], Ordering::Release);
        self.old_line_bitmap[3].store(lines[3], Ordering::Release);
    }

    /// Returns the union of `old_line_bitmap` and `curr_line_bitmap` (usable lines only).
    #[inline]
    #[must_use]
    pub fn combine_old_and_curr_lines(&self) -> [u64; 4] {
        [
            (self.old_line_bitmap[0].load(Ordering::Acquire)
                | self.curr_line_bitmap[0].load(Ordering::Acquire))
                & !HEADER_LINES_MASK,
            self.old_line_bitmap[1].load(Ordering::Acquire)
                | self.curr_line_bitmap[1].load(Ordering::Acquire),
            self.old_line_bitmap[2].load(Ordering::Acquire)
                | self.curr_line_bitmap[2].load(Ordering::Acquire),
            self.old_line_bitmap[3].load(Ordering::Acquire)
                | self.curr_line_bitmap[3].load(Ordering::Acquire),
        ]
    }

    /// Counts usable lines (`FIRST_USABLE_LINE..LINES_PER_BLOCK`) set in `lines`.
    #[inline]
    #[must_use]
    pub const fn count_usable_lines(lines: [u64; 4]) -> usize {
        ((lines[0] & !HEADER_LINES_MASK).count_ones()
            + lines[1].count_ones()
            + lines[2].count_ones()
            + lines[3].count_ones()) as usize
    }

    /// Returns `true` if `line_idx` is occupied by promoted `GEN_OLD` objects.
    #[inline]
    #[must_use]
    pub fn is_old_line(&self, line_idx: usize) -> bool {
        if !(FIRST_USABLE_LINE..LINES_PER_BLOCK).contains(&line_idx) {
            return false;
        }
        let word_idx = line_idx >> 6;
        let bit = 1u64 << (line_idx & 63);
        self.old_line_bitmap
            .get(word_idx)
            .is_some_and(|w| (w.load(Ordering::Acquire) & bit) != 0)
    }

    /// Expands the 4 lines covered by `obj_start_bitmap[word_idx]` (`word_idx` in `0..64`)
    /// from `old_line_bitmap` into a 64-bit granule mask (`1` = old line, `0` = young hole line).
    #[inline]
    #[must_use]
    pub fn old_granule_mask(&self, word_idx: usize) -> u64 {
        let base_line = word_idx * 4;
        let line_word_idx = base_line >> 6;
        let line_bit_shift = base_line & 63;
        let nibble = self
            .old_line_bitmap
            .get(line_word_idx)
            .map_or(0, |w| (w.load(Ordering::Acquire) >> line_bit_shift) & 0xF);
        let mut mask = 0u64;
        if (nibble & 0b0001) != 0 {
            mask |= 0x0000_0000_0000_FFFF;
        }
        if (nibble & 0b0010) != 0 {
            mask |= 0x0000_0000_FFFF_0000;
        }
        if (nibble & 0b0100) != 0 {
            mask |= 0x0000_FFFF_0000_0000;
        }
        if (nibble & 0b1000) != 0 {
            mask |= 0xFFFF_0000_0000_0000;
        }
        mask
    }

    /// Tallies one marked surviving object of `charged_bytes` in this block.
    #[inline]
    pub fn record_marked_object(&self, charged_bytes: usize) {
        self.cycle_live_objects.fetch_add(1, Ordering::Relaxed);
        self.cycle_live_bytes
            .fetch_add(charged_bytes, Ordering::Relaxed);
    }

    /// Marks the inline card containing `offset` dirty (used on Wasm32/Miri/Windows).
    ///
    /// Executes a `SeqCst` fence first to pair with `scan_and_clear_dirty_cards` and eliminate
    /// Dekker store-load reordering between the preceding reference write and card observation.
    #[inline]
    pub fn mark_inline_card(&self, offset: usize) {
        std::sync::atomic::fence(Ordering::SeqCst);
        self.mark_inline_card_unfenced(offset);
    }

    /// Marks the inline card containing `offset` dirty after the caller has already emitted a
    /// `SeqCst` fence covering the preceding reference store(s).
    #[inline]
    pub(super) fn mark_inline_card_unfenced(&self, offset: usize) {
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

    /// Finds the next contiguous hole of free lines in `prev_line_bitmap` starting at or after
    /// `from_line` whose byte span is at least `min_bytes`.
    #[inline]
    #[must_use]
    pub fn find_free_hole_at_least(
        &self,
        from_line: usize,
        min_bytes: usize,
    ) -> Option<(usize, usize)> {
        let mut probe = from_line.max(FIRST_USABLE_LINE);
        while let Some((start_line, end_line)) = self.next_free_hole(probe) {
            if (end_line - start_line) * super::LINE_SIZE >= min_bytes {
                return Some((start_line, end_line));
            }
            probe = end_line;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::BLOCK_STATE_FULL;

    fn test_block() -> Box<BlockHeader> {
        let mut blk = Box::new(BlockHeader {
            block_index: 0,
            span_blocks: 1,
            state: AtomicU8::new(BLOCK_STATE_FULL),
            generation: AtomicU8::new(GEN_YOUNG),
            age: AtomicU8::new(0),
            has_drop_objects: AtomicBool::new(false),
            has_young_allocs: AtomicBool::new(false),
            sweep_cycle_id: AtomicU32::new(0),
            los_marked_cycle_id: AtomicU32::new(0),
            tams_cycle_id: AtomicU32::new(0),
            dirty_payload_end: AtomicU32::new(0),
            charged_bytes: AtomicUsize::new(0),
            object_count: AtomicU32::new(0),
            old_object_count: AtomicU32::new(0),
            old_charged_bytes: AtomicUsize::new(0),
            cycle_live_objects: AtomicU32::new(0),
            cycle_live_bytes: AtomicUsize::new(0),
            drop_list: AtomicPtr::new(std::ptr::null_mut()),
            prev_line_bitmap: std::array::from_fn(|_| AtomicU64::new(0)),
            curr_line_bitmap: std::array::from_fn(|_| AtomicU64::new(0)),
            old_line_bitmap: std::array::from_fn(|_| AtomicU64::new(0)),
            cards: std::array::from_fn(|_| AtomicU8::new(CARD_CLEAN)),
            obj_start_bitmap: std::array::from_fn(|_| AtomicU64::new(0)),
            mark_bitmap: std::array::from_fn(|_| AtomicU64::new(0)),
        });
        blk.init(0, 1, BLOCK_STATE_FULL);
        blk
    }

    #[test]
    fn old_granule_mask_matches_exact_object_start_bits() {
        let blk = test_block();
        // Mark line 6 (offset 1536, word 1, bits 32..48) and line 255 (offset 65280, word 63, bits 48..64).
        blk.mark_lines(BLOCK_HEADER_SIZE, 32);
        blk.mark_lines(BLOCK_SIZE - 32, 32);
        blk.copy_curr_to_old_lines();

        assert!(blk.is_old_line(FIRST_USABLE_LINE));
        assert!(!blk.is_old_line(FIRST_USABLE_LINE + 1));
        assert!(blk.is_old_line(LINES_PER_BLOCK - 1));
        assert_eq!(blk.old_granule_mask(1), 0x0000_FFFF_0000_0000);
        assert_eq!(blk.old_granule_mask(63), 0xFFFF_0000_0000_0000);
        assert_eq!(blk.old_granule_mask(2), 0);
    }

    #[test]
    fn find_free_hole_at_least_skips_small_holes() {
        let blk = test_block();
        // Occupy line 7 (leaving a 1-line = 256 B hole at line 6, then a huge hole at 8..256).
        blk.mark_lines(7 * super::super::LINE_SIZE, 32);
        blk.publish_swept_lines();

        assert_eq!(
            blk.find_free_hole_at_least(FIRST_USABLE_LINE, 256),
            Some((6, 7))
        );
        assert_eq!(
            blk.find_free_hole_at_least(FIRST_USABLE_LINE, 512),
            Some((8, LINES_PER_BLOCK))
        );
    }
}
