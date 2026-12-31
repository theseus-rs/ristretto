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

mod block;
mod cards;
mod los;

pub(crate) use block::DropEntry;
pub use block::{BlockHeader, INLINE_CARDS_OFFSET, MARK_BITMAP_OFFSET, OBJ_START_BITMAP_OFFSET};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
pub(crate) use los::ArenaLosSpan;
pub(crate) use los::{ExternalLosEntry, LargeAllocation};

use crate::error::{Error, Result};
use crate::header::{HEADER_SIZE, ObjectHeader};
use std::alloc::{Layout, alloc_zeroed, dealloc};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::Mutex;
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::atomic::{AtomicUsize, Ordering};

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
/// Card already scanned during `Marking` that still references a young object.
///
/// Retained for the next Young GC's `RootScan` while skipped by the current cycle's `Remark`
/// unless a mutator subsequently dirties it back to [`CARD_DIRTY`].
pub const CARD_RETAINED: u8 = 2;

/// Size of one Green Tea marking page (8 KiB, 8 pages per 64 KiB Immix block).
///
/// Each page covers 512 × 16 B granules = 512 bits = exactly one 64-byte CPU cache line
/// in both `mark_bitmap` (`seen`) and `scanned_bitmap` (`scanned`).
pub const MARK_PAGE_SIZE: usize = 8_192;
/// `1 << 13 == 8_192`.
pub const MARK_PAGE_SHIFT: usize = 13;
/// Number of 8 KiB Green Tea marking pages per 64 KiB Immix block.
pub const MARK_PAGES_PER_BLOCK: usize = BLOCK_SIZE / MARK_PAGE_SIZE;
/// Number of `u64` bitmap words per 8 KiB marking page (`8 × 64 = 512` granules = 64 B).
pub const MARK_WORDS_PER_PAGE: usize = 64 / MARK_PAGES_PER_BLOCK;

/// Bytes reserved at the start of every 64 KiB block for [`BlockHeader`] (8 lines = 2048 B,
/// card-aligned to 4 × 512 B, accommodating Green Tea `scanned_bitmap` and `GEN_MIXED` `old_line_bitmap`).
pub const BLOCK_HEADER_SIZE: usize = 2_048;
/// First line index usable for object payloads (`2048 / 256 == 8`).
pub const FIRST_USABLE_LINE: usize = BLOCK_HEADER_SIZE / LINE_SIZE;
/// Usable payload bytes per 64 KiB block (`63_488` bytes, 96.88% utilization).
pub const USABLE_BLOCK_BYTES: usize = BLOCK_SIZE - BLOCK_HEADER_SIZE;

const _: () = assert!(BLOCK_HEADER_SIZE.is_multiple_of(CARD_SIZE));
const _: () = assert!(BLOCK_HEADER_SIZE.is_multiple_of(LINE_SIZE));
const _: () = assert!(MARK_PAGES_PER_BLOCK == 8);
const _: () = assert!(MARK_WORDS_PER_PAGE == 8);

/// Maximum aligned object size (including 16-byte header) allocated inside Immix TLAB blocks.
/// Larger objects allocate in Large Object Space (block spans or external LOS).
pub const MAX_IMMIX_OBJECT_SIZE: usize = 16_384;

/// Blocks with at most this many marked lines (out of 248 usable) are recycled for hole allocation.
pub const RECYCLE_LINE_LIMIT: usize = 224;

/// Post-Full-GC old blocks with at most this many live lines (out of 248 usable)
/// transition to `GEN_MIXED` so their free lines are recycled by young TLABs.
///
/// Denser old blocks (`201..=RECYCLE_LINE_LIMIT`) enter `old_recyclable_blocks` for
/// pretenured old-space allocation while staying invisible to Young GC sweeps.
pub const OLD_RECYCLE_LINE_LIMIT: usize = 200;

/// Minimum contiguous free-line hole size (8 × 256 B lines = 2 KiB) for Immix block recycling.
///
/// Prevents hyper-fragmented blocks with only tiny 256 B cracks from being repeatedly probed on
/// every TLAB refill while preserving compact block reuse on tight heaps.
pub const MIN_PREFERRED_HOLE_BYTES: usize = 2048;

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
/// Mixed generation marker on a recycled old block whose pinned old lines live in `old_line_bitmap`
/// while free lines serve normal young TLAB allocations (never mixing young & old on the same line).
pub const GEN_MIXED: u8 = 2;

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
    /// True if any initialized block was coalesced into `free_spans` before `should_decommit_excess`
    /// became true, so `trim_idle_blocks_to_target` sweeps and decommits residual dirty free spans.
    free_spans_dirty: bool,
    /// Active single/small Immix blocks currently in use (full/recyclable/allocating).
    active_blocks: Vec<usize>,
    /// Active arena LOS spans (`start_block`, `span_blocks`, `charged_bytes`).
    active_los_spans: Vec<ArenaLosSpan>,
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

/// Slab-allocated Immix blocks used on 32-bit targets, Miri, non-Unix platforms, and as an
/// unbounded overflow fallback when the 64-bit Unix contiguous `mmap` reservation fills up.
#[expect(clippy::struct_field_names, reason = "explicit block pool roles")]
struct SlabState {
    all_blocks: Vec<NonNull<BlockHeader>>,
    free_blocks: Vec<NonNull<BlockHeader>>,
    /// Active 64 KiB-aligned Immix slab blocks keyed by base address for O(1) lookup.
    active_blocks: HashMap<usize, NonNull<BlockHeader>>,
}

// SAFETY: heap-owned aligned blocks synchronized by mutex.
unsafe impl Send for SlabState {}
// SAFETY: synchronized by mutex in `Arena`.
unsafe impl Sync for SlabState {}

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

impl SlabState {
    fn new() -> Self {
        Self {
            all_blocks: Vec::new(),
            free_blocks: Vec::new(),
            active_blocks: HashMap::new(),
        }
    }

    fn acquire_empty_block(&mut self, tams_cycle_id: u64) -> Result<*mut BlockHeader> {
        if let Some(block) = self.free_blocks.pop() {
            // SAFETY: block owned exclusively by free list.
            unsafe {
                block.as_ref().reset_for_reuse(BLOCK_STATE_ALLOCATING, 1);
                block
                    .as_ref()
                    .tams_cycle_id
                    .store(tams_cycle_id, Ordering::Release);
            }
            self.active_blocks.insert(block.as_ptr() as usize, block);
            return Ok(block.as_ptr());
        }
        let layout =
            Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE).map_err(|_| Error::OutOfMemory)?;
        // SAFETY: non-zero aligned layout.
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw.cast::<BlockHeader>()) else {
            return Err(Error::OutOfMemory);
        };
        // SAFETY: freshly allocated zeroed block, exclusively owned here.
        unsafe {
            (&mut *ptr.as_ptr()).init(u32::MAX, 1, BLOCK_STATE_ALLOCATING);
            (&*ptr.as_ptr())
                .tams_cycle_id
                .store(tams_cycle_id, Ordering::Release);
        }
        self.all_blocks.push(ptr);
        self.active_blocks.insert(ptr.as_ptr() as usize, ptr);
        Ok(ptr.as_ptr())
    }

    fn reclaim_blocks(&mut self, freed: &[*mut BlockHeader], decommit_excess: bool) {
        const MAX_CACHED_FREE_SLABS: usize = 64;
        // Wasm linear memory never shrinks back to the host OS, so deallocating idle slab blocks
        // back to `dlmalloc` only forces redundant `alloc_zeroed(64 KiB)` page zeroing on reuse.
        let should_decommit = decommit_excess && !cfg!(target_family = "wasm");
        let layout = Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE).ok();
        let mut to_dealloc = Vec::new();
        for &blk in freed {
            // SAFETY: `blk` is a valid empty block owned exclusively by sweep.
            unsafe {
                (&*blk).reset_for_reuse(BLOCK_STATE_FREE, 1);
            }
            if let Some(nn) = NonNull::new(blk) {
                self.active_blocks.remove(&(blk as usize));
                if should_decommit && self.free_blocks.len() >= MAX_CACHED_FREE_SLABS {
                    to_dealloc.push(nn);
                } else {
                    self.free_blocks.push(nn);
                }
            }
        }
        if !to_dealloc.is_empty()
            && let Some(layout) = layout
        {
            let remove_addrs: std::collections::HashSet<usize> =
                to_dealloc.iter().map(|nn| nn.as_ptr() as usize).collect();
            self.all_blocks
                .retain(|b| !remove_addrs.contains(&(b.as_ptr() as usize)));
            for nn in to_dealloc {
                // SAFETY: `nn` is empty, removed from `active_blocks` and `all_blocks`, and
                // was allocated with `layout`.
                unsafe {
                    nn.as_ref().free_drop_list();
                    dealloc(nn.as_ptr().cast(), layout);
                }
            }
        }
    }
}

/// Two-tier recyclable pool for young and sparse `GEN_MIXED` blocks:
/// - `preferred`: blocks with at least one contiguous hole `>= MIN_PREFERRED_HOLE_BYTES`, probed
///   on normal TLAB refills with bounded O(1) cost.
/// - `small`: blocks with `live_lines <= limit` whose largest free hole is `256..MIN_PREFERRED_HOLE_BYTES`,
///   kept off the fast path and consulted only when `min_bytes < MIN_PREFERRED_HOLE_BYTES` (tight
///   bounded-heap OOM fallback) so fragmented heaps never OOM prematurely while free holes remain.
#[derive(Default)]
struct RecyclablePools {
    preferred: Vec<*mut BlockHeader>,
    small: Vec<*mut BlockHeader>,
}

// SAFETY: pointers in `RecyclablePools` reference `Arena`-owned Immix blocks synchronized by `Mutex`.
unsafe impl Send for RecyclablePools {}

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
    /// When `true` (unbounded heap or huge `-Xmx` exceeding half the VA reservation),
    /// `acquire_empty_block` falls back to 64 KiB slab blocks with inline cards once the
    /// contiguous `mmap` arena is full.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    allow_slab_overflow: bool,
    /// Set once the first overflow slab block is allocated so hot paths avoid locking `overflow_slabs`.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    has_overflow_slabs: AtomicBool,
    /// Overflow 64 KiB slab blocks allocated outside the contiguous `mmap` reservation.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    overflow_slabs: Mutex<SlabState>,
    #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
    slabs: Mutex<SlabState>,
    /// Recyclable Immix blocks ready for hole-allocation TLABs (`GEN_YOUNG` and sparse `GEN_MIXED`),
    /// split into preferred-hole (`>= MIN_PREFERRED_HOLE_BYTES`) and small-hole fallback tiers
    /// under one mutex so demotion and sweep clearing are atomic.
    recyclable_blocks: Mutex<RecyclablePools>,
    /// Lock-free approximate length of `recyclable_blocks.preferred` (exact under its mutex) so
    /// mutators skip locking on every TLAB refill when the preferred recyclable pool is empty.
    recyclable_count: AtomicUsize,
    /// Lock-free approximate length of `recyclable_blocks.small` (exact under its mutex).
    small_recyclable_count: AtomicUsize,
    /// Moderately sparse `GEN_OLD` blocks (`OLD_RECYCLE_LINE_LIMIT < live_lines <= RECYCLE_LINE_LIMIT`)
    /// retained for pretenured old-space allocation without incurring Young GC sweep overhead.
    old_recyclable_blocks: Mutex<Vec<*mut BlockHeader>>,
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
    let Some(total) = bytes.checked_add(BLOCK_SIZE) else {
        return Err(Error::OutOfMemory);
    };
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
    let Some(ptr) = NonNull::new(aligned_ptr) else {
        return Err(Error::OutOfMemory);
    };
    Ok(ptr)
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
            Self::new_with_reserved_bytes(max_heap_bytes, reserved_bytes)
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            Ok(Self {
                slabs: Mutex::new(SlabState::new()),
                recyclable_blocks: Mutex::new(RecyclablePools::default()),
                recyclable_count: AtomicUsize::new(0),
                small_recyclable_count: AtomicUsize::new(0),
                old_recyclable_blocks: Mutex::new(Vec::new()),
                external_los: Mutex::new(Vec::new()),
                max_heap_bytes,
                committed_blocks: AtomicUsize::new(0),
            })
        }
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    pub(crate) fn new_with_reserved_bytes(
        max_heap_bytes: usize,
        reserved_bytes: usize,
    ) -> Result<Self> {
        let reserved_bytes = (reserved_bytes.max(BLOCK_SIZE) + BLOCK_MASK) & !BLOCK_MASK;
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
            free_spans_dirty: false,
            active_blocks: Vec::new(),
            active_los_spans: Vec::new(),
        };
        let allow_slab_overflow =
            max_heap_bytes == usize::MAX || max_heap_bytes > reserved_bytes / 2;
        Ok(Self {
            contiguous: Mutex::new(state),
            arena_ptr: base,
            arena_base: base_addr,
            arena_end: base_addr + reserved_bytes,
            initialized_blocks: AtomicUsize::new(0),
            card_table_ptr,
            card_table_len: card_count,
            card_table_bias,
            allow_slab_overflow,
            has_overflow_slabs: AtomicBool::new(false),
            overflow_slabs: Mutex::new(SlabState::new()),
            recyclable_blocks: Mutex::new(RecyclablePools::default()),
            recyclable_count: AtomicUsize::new(0),
            small_recyclable_count: AtomicUsize::new(0),
            old_recyclable_blocks: Mutex::new(Vec::new()),
            external_los: Mutex::new(Vec::new()),
            max_heap_bytes,
            committed_blocks: AtomicUsize::new(0),
        })
    }

    /// Returns `true` if every non-LOS Immix block in this arena is guaranteed to lie inside
    /// the contiguous `[arena_base, arena_end)` `mmap` region (allowing branchless JIT card marks).
    #[inline]
    #[must_use]
    pub const fn is_always_contiguous(&self) -> bool {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            !self.allow_slab_overflow
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            false
        }
    }

    /// Returns `true` if this arena uses inline per-block cards in [`BlockHeader::cards`] rather
    /// than a flat contiguous card table (Wasm32, 32-bit, Windows, Miri).
    ///
    /// Note that on 64-bit Unix, even when `is_always_contiguous()` is `false` (unbounded heap
    /// permitting slab overflow), the arena still uses its flat contiguous card table for both
    /// Immix blocks and multi-block Arena LOS spans, so `uses_inline_cards()` is `false`.
    #[inline]
    #[must_use]
    pub const fn uses_inline_cards(&self) -> bool {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            false
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            true
        }
    }

    /// Configured maximum logical heap bytes.
    #[inline]
    #[must_use]
    pub const fn max_heap_bytes(&self) -> usize {
        self.max_heap_bytes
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

    /// Returns the number of currently active/committed 64 KiB arena blocks (Immix + LOS).
    #[inline]
    #[must_use]
    pub fn committed_blocks(&self) -> usize {
        self.committed_blocks.load(Ordering::Relaxed)
    }

    /// Acquires up to `out.len()` fresh empty 64 KiB Immix blocks in a single arena lock
    /// acquisition, drastically reducing multi-threaded TLAB refill lock contention.
    ///
    /// Returns the number of blocks placed into `out[..n]` (`>= 1` on `Ok`).
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if zero empty blocks are available.
    #[expect(
        clippy::too_many_lines,
        reason = "batch empty-block acquisition initializes block headers, bitmaps, and card slices under one arena lock"
    )]
    pub fn acquire_empty_block_batch(
        &self,
        tams_cycle_id: u64,
        out: &mut [*mut BlockHeader],
    ) -> Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let mut state = self
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut count = 0usize;
            while count < out.len() {
                let block_idx = if let Some(idx) = state.free_singles.pop() {
                    idx
                } else if let Some(idx) = state.free_singles_zeroed.pop() {
                    idx
                } else if let Some((&start, &len)) = state.free_spans.iter().next() {
                    state.free_spans.remove(&start);
                    if len > 1 {
                        state.free_spans.insert(start + 1, len - 1);
                    }
                    start
                } else {
                    break;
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
                    // SAFETY: previously initialized block owned exclusively by free pool.
                    unsafe {
                        (&mut *ptr).block_index = u32::try_from(block_idx).unwrap_or(u32::MAX);
                        (&mut *ptr).span_blocks = 1;
                        (&*ptr).reset_for_immix_alloc();
                    }
                }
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
                if let Some(slot) = out.get_mut(count) {
                    *slot = ptr;
                    count += 1;
                }
            }
            drop(state);
            if count > 0 {
                self.committed_blocks.fetch_add(count, Ordering::Relaxed);
                return Ok(count);
            }
            let blk = self.acquire_empty_block(tams_cycle_id)?;
            if let Some(slot) = out.first_mut() {
                *slot = blk;
                return Ok(1);
            }
            Ok(0)
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let blk = self.acquire_empty_block(tams_cycle_id)?;
            if let Some(slot) = out.first_mut() {
                *slot = blk;
                return Ok(1);
            }
            Ok(0)
        }
    }

    /// Acquires a fresh empty 64 KiB Immix block for a TLAB (state = `BLOCK_STATE_ALLOCATING`),
    /// stamping `tams_cycle_id` for sound post-`RootScan` G1-TAMS black allocation.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if the arena has no free block available.
    pub fn acquire_empty_block(&self, tams_cycle_id: u64) -> Result<*mut BlockHeader> {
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
                    drop(state);
                    if !self.allow_slab_overflow {
                        return Err(Error::OutOfMemory);
                    }
                    let mut slabs = self
                        .overflow_slabs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let ptr = slabs.acquire_empty_block(tams_cycle_id)?;
                    self.has_overflow_slabs.store(true, Ordering::Release);
                    self.committed_blocks.fetch_add(1, Ordering::Relaxed);
                    return Ok(ptr);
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
                // restore `block_index` in case `madvise(MADV_DONTNEED)` zeroed page 0.
                unsafe {
                    (&mut *ptr).block_index = u32::try_from(block_idx).unwrap_or(u32::MAX);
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
            let ptr = state.acquire_empty_block(tams_cycle_id)?;
            self.committed_blocks.fetch_add(1, Ordering::Relaxed);
            Ok(ptr)
        }
    }

    /// Returns the number of currently queued recyclable young/mixed Immix blocks
    /// (preferred-hole plus small-hole fallback pools).
    #[inline]
    #[must_use]
    pub fn recyclable_young_blocks(&self) -> usize {
        let pools = self
            .recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pools.preferred.len() + pools.small.len()
    }

    /// Returns the number of currently queued recyclable old/mixed Immix blocks
    /// (sparse `GEN_MIXED` blocks in `recyclable_blocks` plus moderately sparse `GEN_OLD`
    /// blocks in `old_recyclable_blocks`).
    #[inline]
    #[must_use]
    pub fn recyclable_old_blocks(&self) -> usize {
        let mixed = {
            let pools = self
                .recyclable_blocks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pools
                .preferred
                .iter()
                .chain(pools.small.iter())
                .filter(|&&blk| {
                    // SAFETY: blocks in `recyclable_blocks` are live arena blocks.
                    unsafe { (&*blk).generation.load(Ordering::Acquire) != GEN_YOUNG }
                })
                .count()
        };
        let pure_old = self
            .old_recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        mixed + pure_old
    }

    /// Acquires a recyclable Immix block (with free-line holes), if one is available.
    #[must_use]
    pub fn acquire_recyclable_block(&self) -> Option<*mut BlockHeader> {
        self.acquire_recyclable_block_for_size(1, 0)
            .map(|(blk, _, _)| blk)
    }

    /// Acquires a recyclable `GEN_YOUNG` or sparse `GEN_MIXED` Immix block containing at least one
    /// contiguous free-line hole of at least `min_bytes`, returning `(block, start_line, end_line)`.
    #[must_use]
    pub fn acquire_recyclable_block_for_size(
        &self,
        min_bytes: usize,
        tams_cycle_id: u64,
    ) -> Option<(*mut BlockHeader, usize, usize)> {
        let allow_small = min_bytes < MIN_PREFERRED_HOLE_BYTES;
        if self.recyclable_count.load(Ordering::Acquire) == 0
            && (!allow_small || self.small_recyclable_count.load(Ordering::Acquire) == 0)
        {
            return None;
        }
        let mut pools = self
            .recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let RecyclablePools { preferred, small } = &mut *pools;
        let demote = (!allow_small).then_some(small as &mut Vec<*mut BlockHeader>);
        let result = pop_recyclable_matching(preferred, min_bytes, tams_cycle_id, 32, demote)
            .or_else(|| {
                if allow_small && !pools.small.is_empty() {
                    let limit = pools.small.len();
                    pop_recyclable_matching(&mut pools.small, min_bytes, tams_cycle_id, limit, None)
                } else {
                    None
                }
            });
        self.recyclable_count
            .store(pools.preferred.len(), Ordering::Release);
        self.small_recyclable_count
            .store(pools.small.len(), Ordering::Release);
        result
    }

    /// Pushes a batch of recyclable young or `GEN_MIXED` blocks onto the preferred recyclable pool
    /// under a single lock acquisition during parallel sweep.
    pub(crate) fn push_recyclable_blocks(&self, blocks: &[*mut BlockHeader]) {
        self.push_recyclable_batches(blocks, &[]);
    }

    /// Pushes preferred-hole and small-hole fallback recyclable blocks atomically under a single
    /// lock acquisition during parallel sweep.
    pub(crate) fn push_recyclable_batches(
        &self,
        preferred_blocks: &[*mut BlockHeader],
        small_blocks: &[*mut BlockHeader],
    ) {
        if preferred_blocks.is_empty() && small_blocks.is_empty() {
            return;
        }
        for &block in preferred_blocks.iter().chain(small_blocks.iter()) {
            // SAFETY: block owned by collector during sweep.
            unsafe {
                (&*block)
                    .state
                    .store(BLOCK_STATE_RECYCLABLE, Ordering::Release);
            }
        }
        let mut pools = self
            .recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !preferred_blocks.is_empty() {
            pools.preferred.extend_from_slice(preferred_blocks);
            self.recyclable_count
                .store(pools.preferred.len(), Ordering::Release);
        }
        if !small_blocks.is_empty() {
            pools.small.extend_from_slice(small_blocks);
            self.small_recyclable_count
                .store(pools.small.len(), Ordering::Release);
        }
    }

    /// Snapshots all currently active Immix blocks for sweeping or card-scanning.
    #[must_use]
    pub fn snapshot_active_blocks(&self) -> Vec<*mut BlockHeader> {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let mut blocks: Vec<*mut BlockHeader> = {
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
            };
            if self.has_overflow_slabs.load(Ordering::Acquire) {
                let slabs = self
                    .overflow_slabs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                blocks.extend(slabs.active_blocks.values().map(|b| b.as_ptr()));
            }
            blocks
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
        } else if self.max_heap_bytes <= 192 * 1024 * 1024 {
            // Keep idle cached single-block slabs tight on memory-constrained targets (e.g.
            // 256 MiB PS3 Linux with `-Xmx64m`..`-Xmx128m`) so RSS tracks `-Xmx` closely.
            (self.max_heap_bytes / BLOCK_SIZE / 8).clamp(16, 256)
        } else {
            (self.max_heap_bytes / BLOCK_SIZE / 4).clamp(64, 4096)
        }
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    fn should_decommit_excess(&self, initialized_blocks: usize) -> bool {
        let keep_bytes = if self.max_heap_bytes == usize::MAX {
            64 * 1024 * 1024
        } else if self.max_heap_bytes <= 192 * 1024 * 1024 {
            self.max_heap_bytes
                .saturating_add(self.max_heap_bytes / 4)
                .min(192 * 1024 * 1024)
        } else {
            self.max_heap_bytes.saturating_mul(2).min(192 * 1024 * 1024)
        };
        initialized_blocks.saturating_mul(BLOCK_SIZE) > keep_bytes
    }

    /// Advises the OS via a single coalesced `madvise(MADV_DONTNEED)` syscall to release all
    /// physical pages (after freeing any lazy `DropList`s) for the exclusively-owned contiguous
    /// free span `[start .. start + len)`.
    ///
    /// Must be called **outside** `self.contiguous.lock()` so mutator TLAB refills never stall
    /// behind kernel TLB shootdowns. `BLOCK_STATE_FREE == 0`, so zeroed pages remain cleanly
    /// invisible to lock-free `is_active_header` / `with_validated_header` probes and `Drop`.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[inline]
    pub(super) fn decommit_span_payloads(
        base: NonNull<u8>,
        start: usize,
        len: usize,
        initialized_blocks: usize,
    ) {
        let end = start.saturating_add(len).min(initialized_blocks);
        if start >= end {
            return;
        }
        for idx in start..end {
            // SAFETY: `idx < initialized_blocks <= num_blocks` lies inside the contiguous mmap
            // arena and is exclusively owned while detached from `active_blocks` / `free_spans`.
            unsafe {
                let blk = base.as_ptr().add(idx * BLOCK_SIZE).cast::<BlockHeader>();
                (&*blk).free_drop_list();
            }
        }
        // SAFETY: `[start..end)` is a 64 KiB-aligned exclusively-owned slice of the anonymous
        // `mmap` arena whose lazy `DropList`s were freed above.
        unsafe {
            let ptr = base.as_ptr().add(start * BLOCK_SIZE);
            libc::madvise(ptr.cast(), (end - start) * BLOCK_SIZE, libc::MADV_DONTNEED);
        }
    }

    /// Merges an unsorted slice of free block indices into maximal contiguous `(start, len)` runs.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    pub(super) fn coalesce_index_runs(indices: &mut [usize]) -> Vec<(usize, usize)> {
        if indices.is_empty() {
            return Vec::new();
        }
        indices.sort_unstable();
        let mut runs = Vec::new();
        let mut iter = indices.iter().copied();
        let Some(mut run_start) = iter.next() else {
            return runs;
        };
        let mut run_len = 1usize;
        for idx in iter {
            if idx == run_start + run_len {
                run_len += 1;
            } else {
                runs.push((run_start, run_len));
                run_start = idx;
                run_len = 1;
            }
        }
        runs.push((run_start, run_len));
        runs
    }

    /// Returns a free Immix block back to the arena's free pool and removes it from `active_blocks`.
    pub(crate) fn reclaim_empty_blocks(&self, freed: &[*mut BlockHeader], decommit_excess: bool) {
        if freed.is_empty() {
            return;
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let mut freed_indices = Vec::with_capacity(freed.len());
            let mut freed_overflow = Vec::new();
            for &blk in freed {
                // SAFETY: `blk` is a valid empty block owned exclusively by sweep.
                let block_index = unsafe { (&*blk).block_index };
                if block_index == u32::MAX {
                    freed_overflow.push(blk);
                } else {
                    // SAFETY: `blk` is empty and exclusively owned.
                    unsafe {
                        (&*blk).reset_for_reuse(BLOCK_STATE_FREE, 1);
                    }
                    let idx = block_index as usize;
                    self.clear_span_cards(idx, 1);
                    freed_indices.push(idx);
                }
            }
            if !freed_indices.is_empty() {
                let mut to_decommit = Vec::new();
                let (base, init_blocks) = {
                    let mut state = self
                        .contiguous
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Remove reclaimed blocks from active_blocks in O(active + freed).
                    let mut remove_set: Vec<usize> = freed_indices.clone();
                    remove_set.sort_unstable();
                    state
                        .active_blocks
                        .retain(|idx| remove_set.binary_search(idx).is_err());

                    // Keep a hot LIFO cache of single blocks for zero-syscall reuse; detach excess
                    // blocks and run coalesced `MADV_DONTNEED` OUTSIDE `contiguous.lock()` before
                    // returning them to `free_spans`.
                    let max_cached_singles = self.max_cached_singles();
                    let above_keep = self.should_decommit_excess(state.initialized_blocks);
                    let do_decommit = decommit_excess && above_keep;
                    for idx in freed_indices {
                        if state.free_singles.len() < max_cached_singles && !do_decommit {
                            state.free_singles.push(idx);
                        } else if do_decommit {
                            to_decommit.push(idx);
                        } else {
                            state.free_spans_dirty = true;
                            coalesce_free_span(&mut state.free_spans, idx, 1);
                        }
                    }
                    (state.base, state.initialized_blocks)
                };
                if !to_decommit.is_empty() {
                    let runs = Self::coalesce_index_runs(&mut to_decommit);
                    for &(start, len) in &runs {
                        Self::decommit_span_payloads(base, start, len, init_blocks);
                    }
                    let mut state = self
                        .contiguous
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (start, len) in runs {
                        coalesce_free_span(&mut state.free_spans, start, len);
                    }
                }
            }
            if !freed_overflow.is_empty() {
                let mut slabs = self
                    .overflow_slabs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slabs.reclaim_blocks(&freed_overflow, decommit_excess);
            }
            self.committed_blocks
                .fetch_sub(freed.len(), Ordering::Relaxed);
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let mut state = self
                .slabs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.reclaim_blocks(freed, decommit_excess);
            self.committed_blocks
                .fetch_sub(freed.len(), Ordering::Relaxed);
        }
    }

    /// Validates without dereferencing `header` that `header` currently points to an active,
    /// 16-byte-aligned, non-reclaimed object start inside this arena's Immix blocks, arena LOS
    /// spans, or external LOS.
    #[must_use]
    pub fn is_active_header(&self, header: *mut ObjectHeader) -> bool {
        if header.is_null() {
            return false;
        }
        let header_addr = header as usize;
        if !header_addr.is_multiple_of(align_of::<ObjectHeader>()) {
            return false;
        }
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
                    BLOCK_STATE_LARGE => {
                        offset_in_block == BLOCK_HEADER_SIZE
                            && blk.object_count.load(Ordering::Acquire) != 0
                    }
                    _ => false,
                };
            }
            if self.has_overflow_slabs.load(Ordering::Acquire) {
                let offset = header_addr & BLOCK_MASK;
                if offset >= BLOCK_HEADER_SIZE {
                    let block_base = header_addr & !BLOCK_MASK;
                    let state = self
                        .overflow_slabs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(block) = state.active_blocks.get(&block_base) {
                        // SAFETY: `block` is an active 64 KiB-aligned overflow slab block.
                        return unsafe { block.as_ref().is_object_start(offset) };
                    }
                }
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
                    let blk = unsafe { block.as_ref() };
                    return matches!(
                        blk.state.load(Ordering::Acquire),
                        BLOCK_STATE_ALLOCATING | BLOCK_STATE_RECYCLABLE | BLOCK_STATE_FULL
                    ) && blk.is_object_start(offset);
                }
            }
        }
        let los = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        los.iter().any(|entry| entry.header == header)
    }

    fn with_validated_slab_header<R, F: FnOnce(ValidatedHeader<'_>) -> Option<R>>(
        slabs: &Mutex<SlabState>,
        header_addr: usize,
        f: F,
    ) -> std::result::Result<Option<R>, F> {
        let offset = header_addr & BLOCK_MASK;
        if offset < BLOCK_HEADER_SIZE {
            return Err(f);
        }
        let block_base = header_addr & !BLOCK_MASK;
        let state = slabs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(block) = state.active_blocks.get(&block_base) else {
            return Err(f);
        };
        // SAFETY: `block` is an active 64 KiB-aligned slab block protected by `state`.
        let blk = unsafe { block.as_ref() };
        let valid = matches!(
            blk.state.load(Ordering::Acquire),
            BLOCK_STATE_ALLOCATING | BLOCK_STATE_RECYCLABLE | BLOCK_STATE_FULL
        ) && blk.is_object_start(offset);
        if !valid {
            return Ok(None);
        }
        // SAFETY: `offset < BLOCK_SIZE`, 16-byte aligned, verified active start.
        let ptr = unsafe {
            block
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<ObjectHeader>()
        };
        Ok(f(ValidatedHeader::Slab(ptr)))
    }

    /// Validates that `header_addr` is a 16-byte-aligned live object start in this arena (Immix
    /// block, arena LOS span, or external LOS) and invokes `f(validated)` while holding the slab
    /// or external-LOS lock when applicable so concurrent reclamation or `dealloc_external_los`
    /// cannot free `header` during `f`.
    pub(crate) fn with_validated_header<R>(
        &self,
        header_addr: usize,
        mut f: impl FnOnce(ValidatedHeader<'_>) -> Option<R>,
    ) -> Option<R> {
        if header_addr == 0 || !header_addr.is_multiple_of(align_of::<ObjectHeader>()) {
            return None;
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            if header_addr >= self.arena_base && header_addr < self.arena_end {
                let offset_in_arena = header_addr - self.arena_base;
                let block_idx = offset_in_arena >> BLOCK_SHIFT;
                let offset_in_block = offset_in_arena & BLOCK_MASK;
                if block_idx >= self.initialized_blocks.load(Ordering::Acquire) {
                    return None;
                }
                // SAFETY: `block_idx < initialized_blocks` within our immutable `mmap` arena.
                let blk = unsafe {
                    &*self
                        .arena_ptr
                        .as_ptr()
                        .add(block_idx * BLOCK_SIZE)
                        .cast::<BlockHeader>()
                };
                let valid = match blk.state.load(Ordering::Acquire) {
                    BLOCK_STATE_ALLOCATING | BLOCK_STATE_RECYCLABLE | BLOCK_STATE_FULL => {
                        blk.is_object_start(offset_in_block)
                    }
                    BLOCK_STATE_LARGE => {
                        offset_in_block == BLOCK_HEADER_SIZE
                            && blk.object_count.load(Ordering::Acquire) != 0
                    }
                    _ => false,
                };
                if !valid {
                    return None;
                }
                // SAFETY: `offset_in_arena < reserved_bytes`, 16-byte aligned, verified active start.
                let ptr = unsafe {
                    self.arena_ptr
                        .as_ptr()
                        .add(offset_in_arena)
                        .cast::<ObjectHeader>()
                };
                return f(ValidatedHeader::Contiguous(ptr));
            }
            if self.has_overflow_slabs.load(Ordering::Acquire) {
                match Self::with_validated_slab_header(&self.overflow_slabs, header_addr, f) {
                    Ok(result) => return result,
                    Err(cont) => f = cont,
                }
            }
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            match Self::with_validated_slab_header(&self.slabs, header_addr, f) {
                Ok(result) => return result,
                Err(cont) => f = cont,
            }
        }
        let los = self
            .external_los
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in los.iter() {
            if entry.header as usize == header_addr {
                return f(ValidatedHeader::ExternalLos(entry));
            }
        }
        None
    }

    /// Recovers a validated `*mut ObjectHeader` with original allocation provenance from a
    /// payload address (`usize`), verifying 16-byte alignment, initialized block watermark,
    /// active block state, and `obj_start_bitmap` / LOS ownership before returning.
    ///
    /// Used on cold compatibility boundaries (`GcWeak::new(..., owner_addr)` and
    /// `Gc::from_raw_rooted`) so even Miri `-Zmiri-strict-provenance` passes cleanly.
    #[must_use]
    pub fn header_from_payload_addr(&self, payload_addr: usize) -> Option<*mut ObjectHeader> {
        let header_addr = payload_addr.checked_sub(HEADER_SIZE)?;
        self.with_validated_header(header_addr, |validated| Some(validated.header()))
    }

    /// Acquires a recyclable `GEN_OLD` block with free-line holes for pretenured old-space
    /// allocation (P2 pretenuring hook), if one is available.
    #[must_use]
    pub fn acquire_old_recyclable_block(&self) -> Option<*mut BlockHeader> {
        let mut list = self
            .old_recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let blk = list.pop()?;
        // SAFETY: block was exclusively stored in the old-recyclable pool.
        unsafe {
            (&*blk)
                .state
                .store(BLOCK_STATE_ALLOCATING, Ordering::Release);
        }
        Some(blk)
    }

    /// Pushes a batch of moderately sparse `GEN_OLD` blocks onto the old-recyclable pool under a
    /// single lock acquisition during parallel Full sweep.
    pub(crate) fn push_old_recyclable_blocks(&self, blocks: &[*mut BlockHeader]) {
        if blocks.is_empty() {
            return;
        }
        for &block in blocks {
            // SAFETY: block owned by collector during sweep.
            unsafe {
                (&*block)
                    .state
                    .store(BLOCK_STATE_RECYCLABLE, Ordering::Release);
            }
        }
        self.old_recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(blocks);
    }

    /// Extracts up to `max_blocks` initialized free blocks starting at `>= cursor` from
    /// `state.free_spans` so they can be `MADV_DONTNEED`-decommitted outside `contiguous.lock()`
    /// without starving concurrent mutator allocations.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    fn extract_free_spans_batch(
        state: &mut ContiguousState,
        cursor: &mut usize,
        max_blocks: usize,
    ) -> Vec<(usize, usize)> {
        let init_blocks = state.initialized_blocks;
        let mut batch = Vec::new();
        let mut taken = 0usize;
        while taken < max_blocks {
            let next_span = state
                .free_spans
                .range(*cursor..)
                .next()
                .map(|(&s, &len)| (s, len));
            let Some((start, len)) = next_span else {
                *cursor = init_blocks;
                break;
            };
            if start >= init_blocks {
                *cursor = init_blocks;
                break;
            }
            let avail = len.min(init_blocks - start);
            let take = avail.min(max_blocks - taken);
            state.free_spans.remove(&start);
            if len > take {
                state.free_spans.insert(start + take, len - take);
            }
            batch.push((start, take));
            taken += take;
            *cursor = start + take;
        }
        batch
    }

    /// Decommits any dirty `free_spans` entries accumulated before `should_decommit_excess` or
    /// coalesced from `free_singles` during multi-block LOS allocation, running all `madvise`
    /// syscalls in bounded batches outside `contiguous.lock()`.
    #[cfg_attr(
        not(all(unix, target_pointer_width = "64", not(miri))),
        expect(
            clippy::unused_self,
            reason = "contiguous Unix arenas decommit dirty free spans while slab targets are a no-op"
        )
    )]
    pub(crate) fn decommit_dirty_free_spans(&self) {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            const BATCH_BLOCKS: usize = 256;
            let (base, mut cursor, init_blocks) = {
                let mut state = self
                    .contiguous
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let init_blocks = state.initialized_blocks;
                if !state.free_spans_dirty || !self.should_decommit_excess(init_blocks) {
                    return;
                }
                state.free_spans_dirty = false;
                (state.base, 0usize, init_blocks)
            };
            while cursor < init_blocks {
                let batch = {
                    let mut state = self
                        .contiguous
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    Self::extract_free_spans_batch(&mut state, &mut cursor, BATCH_BLOCKS)
                };
                if batch.is_empty() {
                    break;
                }
                for &(start, len) in &batch {
                    Self::decommit_span_payloads(base, start, len, init_blocks);
                }
                let mut state = self
                    .contiguous
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (start, len) in batch {
                    coalesce_free_span(&mut state.free_spans, start, len);
                }
            }
        }
    }

    /// Trims excess idle cached single blocks above `target_keep_bytes`, advising the OS via
    /// coalesced `madvise(MADV_DONTNEED)` outside `contiguous.lock()` and returning freed blocks
    /// to `free_spans` (DATAS RSS shrink).
    ///
    /// Returns the number of 64 KiB blocks trimmed (always `0` on Wasm/Miri/non-Unix).
    #[cfg_attr(
        not(all(unix, target_pointer_width = "64", not(miri))),
        expect(
            clippy::unused_self,
            reason = "contiguous Unix arenas trim idle mmap singles while slab targets are a no-op"
        )
    )]
    pub(crate) fn trim_idle_blocks_to_target(&self, target_keep_bytes: usize) -> usize {
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            const BATCH_BLOCKS: usize = 256;
            let max_cached = self.max_cached_singles();
            let keep_singles = (target_keep_bytes / BLOCK_SIZE / 4).clamp(8, max_cached);
            let mut trimmed = 0usize;
            let (base, init_blocks, mut to_trim_singles, sweep_dirty_spans) = {
                let mut state = self
                    .contiguous
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut singles = Vec::new();
                while state.free_singles.len() + state.free_singles_zeroed.len() > keep_singles {
                    if let Some(i) = state.free_singles.pop() {
                        singles.push(i);
                    } else if let Some(i) = state.free_singles_zeroed.pop() {
                        singles.push(i);
                    } else {
                        break;
                    }
                }
                let init_blocks = state.initialized_blocks;
                let sweep_dirty =
                    state.free_spans_dirty && self.should_decommit_excess(init_blocks);
                if sweep_dirty {
                    state.free_spans_dirty = false;
                }
                (state.base, init_blocks, singles, sweep_dirty)
            };
            if !to_trim_singles.is_empty() {
                trimmed = trimmed.saturating_add(to_trim_singles.len());
                let runs = Self::coalesce_index_runs(&mut to_trim_singles);
                for &(start, len) in &runs {
                    Self::decommit_span_payloads(base, start, len, init_blocks);
                }
                let mut state = self
                    .contiguous
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (start, len) in runs {
                    coalesce_free_span(&mut state.free_spans, start, len);
                }
            }
            if sweep_dirty_spans {
                let mut cursor = 0usize;
                while cursor < init_blocks {
                    let batch = {
                        let mut state = self
                            .contiguous
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        Self::extract_free_spans_batch(&mut state, &mut cursor, BATCH_BLOCKS)
                    };
                    if batch.is_empty() {
                        break;
                    }
                    for &(start, len) in &batch {
                        Self::decommit_span_payloads(base, start, len, init_blocks);
                        trimmed = trimmed.saturating_add(len);
                    }
                    let mut state = self
                        .contiguous
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (start, len) in batch {
                        coalesce_free_span(&mut state.free_spans, start, len);
                    }
                }
            }
            trimmed
        }
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        {
            let _ = target_keep_bytes;
            0
        }
    }

    /// Clears the young/`GEN_MIXED` recyclable block queues (called before minor sweep).
    pub(crate) fn clear_recyclable_pool(&self) {
        let mut pools = self
            .recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pools.preferred.clear();
        pools.small.clear();
        self.recyclable_count.store(0, Ordering::Release);
        self.small_recyclable_count.store(0, Ordering::Release);
    }

    /// Clears both young/mixed and pure old recyclable pools (called before full sweep).
    pub(crate) fn clear_all_recyclable_pools(&self) {
        self.clear_recyclable_pool();
        self.old_recyclable_blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// Bounded LIFO scan over a recyclable block pool for a block containing a free-line hole
/// of at least `min_bytes`. When `demote_small` is `Some`, blocks that fail a preferred-size
/// probe (`min_bytes <= MIN_PREFERRED_HOLE_BYTES`) yet still contain smaller free lines are
/// moved to `demote_small` instead of being marked `BLOCK_STATE_FULL`.
fn pop_recyclable_matching(
    list: &mut Vec<*mut BlockHeader>,
    min_bytes: usize,
    tams_cycle_id: u64,
    max_probe: usize,
    mut demote_small: Option<&mut Vec<*mut BlockHeader>>,
) -> Option<(*mut BlockHeader, usize, usize)> {
    let mut probed = 0usize;
    let mut idx = list.len();
    while idx > 0 && probed < max_probe {
        idx -= 1;
        probed += 1;
        let Some(&blk) = list.get(idx) else {
            break;
        };
        // SAFETY: blocks in recyclable pools are live, non-allocating arena blocks.
        let hdr = unsafe { &*blk };
        if let Some((start_line, end_line)) =
            hdr.find_free_hole_at_least(FIRST_USABLE_LINE, min_bytes)
        {
            list.swap_remove(idx);
            hdr.tams_cycle_id.store(tams_cycle_id, Ordering::Relaxed);
            hdr.state.store(BLOCK_STATE_ALLOCATING, Ordering::Release);
            return Some((blk, start_line, end_line));
        }
        if hdr.next_free_hole(FIRST_USABLE_LINE).is_none() {
            list.swap_remove(idx);
            hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
        } else if min_bytes <= MIN_PREFERRED_HOLE_BYTES
            && let Some(demoted) = demote_small.as_deref_mut()
        {
            list.swap_remove(idx);
            demoted.push(blk);
        }
    }
    None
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

/// Result of validating a header address against [`Arena`] storage.
pub(crate) enum ValidatedHeader<'a> {
    /// Lock-free contiguous 64-bit Unix `mmap` arena Immix block or Arena LOS span.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    Contiguous(*mut ObjectHeader),
    /// Non-contiguous slab block held under `Arena::slabs` or `Arena::overflow_slabs`.
    Slab(*mut ObjectHeader),
    /// External LOS allocation held under `Arena::external_los`.
    ExternalLos(&'a ExternalLosEntry),
}

impl ValidatedHeader<'_> {
    #[inline]
    pub(crate) const fn header(&self) -> *mut ObjectHeader {
        match self {
            #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
            Self::Contiguous(ptr) => *ptr,
            Self::Slab(ptr) => *ptr,
            Self::ExternalLos(entry) => entry.header,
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

#[cfg(all(test, unix, target_pointer_width = "64", not(miri)))]
mod tests {
    use super::*;
    use crate::header::{EXTERNAL_LOS_BIT, LOS_BIT};

    #[test]
    #[expect(clippy::too_many_lines, reason = "exercises all arena storage tiers")]
    fn arena_overflow_slabs_trim_decommit_and_validation_paths() {
        // 1) mmap overflow guard.
        assert!(mmap_aligned_arena(usize::MAX).is_err());

        // 2) Arena with slab overflow disabled: second block returns OutOfMemory.
        let strict = Arena::new_with_reserved_bytes(BLOCK_SIZE / 2, BLOCK_SIZE).expect("strict");
        assert_eq!(strict.max_heap_bytes(), BLOCK_SIZE / 2);
        assert!(format!("{strict:?}").contains("Arena"));
        let b0 = strict.acquire_empty_block(1).expect("first block");
        assert!(strict.acquire_empty_block(1).is_err());
        strict.reclaim_empty_blocks(&[b0], false);

        // 3) Overflow slab allocation, caching, reuse, and deallocation past MAX_CACHED_FREE_SLABS (64).
        let overflow = Arena::new_with_reserved_bytes(usize::MAX, BLOCK_SIZE).expect("overflow");
        let _contig = overflow.acquire_empty_block(1).expect("contig");
        let mut slabs = Vec::new();
        for _ in 0..68 {
            slabs.push(overflow.acquire_empty_block(1).expect("overflow slab"));
        }
        // Validate active header checks on overflow slab and invalid pointers.
        assert!(!overflow.is_active_header(std::ptr::null_mut()));
        assert!(!overflow.is_active_header(std::ptr::without_provenance_mut(3)));
        let first_slab = slabs.first().copied().expect("first slab");
        // SAFETY: `first_slab` is a live block; offset inside header fails validation, valid start passes.
        unsafe {
            let hdr_inside_block_hdr = first_slab.cast::<u8>().add(16).cast::<ObjectHeader>();
            assert!(!overflow.is_active_header(hdr_inside_block_hdr));
            assert!(
                overflow
                    .with_validated_header(hdr_inside_block_hdr as usize, |_| Some(()))
                    .is_none()
            );

            let valid_off = BLOCK_HEADER_SIZE;
            let obj_ptr = first_slab
                .cast::<u8>()
                .add(valid_off)
                .cast::<ObjectHeader>();
            // Before marking object start, validation returns None.
            assert!(!overflow.is_active_header(obj_ptr));
            assert!(
                overflow
                    .with_validated_header(obj_ptr as usize, |_| Some(()))
                    .is_none()
            );
            (&*first_slab).set_object_start(valid_off);
            assert!(overflow.is_active_header(obj_ptr));
            assert!(
                overflow
                    .with_validated_header(obj_ptr as usize, |_| Some(42usize))
                    .is_some()
            );
            (&*first_slab).clear_object_start(valid_off);
        }
        // Release all overflow slabs with decommit enabled -> caches 64 and deallocs excess.
        overflow.reclaim_empty_blocks(&slabs, true);
        // Re-acquiring reuses a cached free slab block.
        let reused = overflow.acquire_empty_block(2).expect("reused slab");
        overflow.reclaim_empty_blocks(&[reused], false);

        // 4) coalesce_index_runs with empty and non-contiguous inputs.
        let mut empty_runs: Vec<usize> = Vec::new();
        assert_eq!(Arena::coalesce_index_runs(&mut empty_runs), Vec::new());
        let mut discontig = vec![5, 1, 2, 3, 7, 8];
        assert_eq!(
            Arena::coalesce_index_runs(&mut discontig),
            vec![(1, 3), (5, 1), (7, 2)]
        );

        // 5) Recyclable pool helpers + full block discarded by pop_recyclable_matching.
        let rec_arena =
            Arena::new_with_reserved_bytes(4 * BLOCK_SIZE, 4 * BLOCK_SIZE).expect("rec");
        assert_eq!(rec_arena.recyclable_young_blocks(), 0);
        let full_blk = rec_arena.acquire_empty_block(1).expect("blk");
        // Mark every usable line occupied so `next_free_hole` returns None.
        // SAFETY: `full_blk` is exclusively owned by this test.
        unsafe {
            let hdr = &*full_blk;
            for line in FIRST_USABLE_LINE..LINES_PER_BLOCK {
                hdr.mark_lines(line * LINE_SIZE, 16);
            }
            hdr.publish_swept_lines();
        }
        rec_arena.push_recyclable_blocks(&[full_blk]);
        assert_eq!(rec_arena.recyclable_young_blocks(), 1);
        assert!(rec_arena.acquire_recyclable_block().is_none());
        assert_eq!(rec_arena.recyclable_young_blocks(), 0);

        // 6) trim_idle_blocks_to_target and decommit_dirty_free_spans with `should_decommit_excess == true`.
        //    `max_heap_bytes = 2 MiB` => `keep_bytes = 4 MiB` (64 blocks); reserving 8 MiB (128 blocks)
        //    and initializing 76 blocks ensures `initialized_blocks * BLOCK_SIZE > keep_bytes`.
        let trim_arena =
            Arena::new_with_reserved_bytes(2 * 1024 * 1024, 8 * 1024 * 1024).expect("trim");
        let mut blocks = Vec::new();
        for _ in 0..76 {
            blocks.push(trim_arena.acquire_empty_block(1).expect("block"));
        }
        // Check uninitialized contiguous address returns false in is_active_header.
        let (base, end) = trim_arena.address_range();
        assert!(end > base);
        let uninit_addr = base + 100 * BLOCK_SIZE + BLOCK_HEADER_SIZE;
        assert!(!trim_arena.is_active_header(std::ptr::with_exposed_provenance_mut(uninit_addr)));

        // Reclaim first 12 blocks with `decommit_excess = true` -> exercises `to_decommit` in `reclaim_empty_blocks`.
        let (first_batch, rest_batch) = blocks.split_at(12);
        trim_arena.reclaim_empty_blocks(first_batch, true);
        // Reclaim remaining 64 blocks with `decommit_excess = false` -> populates `free_singles`.
        trim_arena.reclaim_empty_blocks(rest_batch, false);
        // Move several singles into `free_singles_zeroed` and seed `free_spans_dirty` so
        // `trim_idle_blocks_to_target(0)` exercises BOTH single trimming and dirty-span batch decommit.
        {
            let mut state = trim_arena
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..10 {
                if let Some(idx) = state.free_singles.pop() {
                    state.free_singles_zeroed.push(idx);
                }
            }
            state.free_spans_dirty = true;
        }
        let trimmed = trim_arena.trim_idle_blocks_to_target(0);
        assert!(trimmed > 0);
        // Exercise `decommit_dirty_free_spans()` directly including `extract_free_spans_batch`.
        {
            let mut state = trim_arena
                .contiguous
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.free_spans_dirty = true;
        }
        trim_arena.decommit_dirty_free_spans();

        // Exercise `push_old_recyclable_blocks`, `acquire_old_recyclable_block`, and `clear_all_recyclable_pools`.
        let old_b1 = trim_arena.acquire_empty_block(2).expect("old b1");
        let old_b2 = trim_arena.acquire_empty_block(2).expect("old b2");
        trim_arena.push_old_recyclable_blocks(&[]);
        trim_arena.push_old_recyclable_blocks(&[old_b1, old_b2]);
        assert!(trim_arena.recyclable_old_blocks() >= 2);
        let popped_old = trim_arena.acquire_old_recyclable_block().expect("pop old");
        trim_arena.clear_recyclable_pool();
        trim_arena.clear_all_recyclable_pools();
        assert!(trim_arena.acquire_old_recyclable_block().is_none());
        trim_arena.reclaim_empty_blocks(&[popped_old, old_b1], false);

        // Exercise `is_active_header` / `with_validated_header` on Arena LOS (`BLOCK_STATE_LARGE`) & External LOS.
        let (arena_los_hdr, is_ext_los, _) = trim_arena
            .allocate_large(BLOCK_SIZE + 64, 16, BLOCK_SIZE + 64, 2, 2)
            .expect("arena los");
        assert!(!is_ext_los);
        assert!(trim_arena.is_active_header(arena_los_hdr));
        assert!(
            trim_arena
                .with_validated_header(arena_los_hdr as usize, |v| Some(v.header()))
                .is_some()
        );
        // Header offset != BLOCK_HEADER_SIZE inside BLOCK_STATE_LARGE fails validation.
        // SAFETY: offset + 16 lies inside the live 2-block Arena LOS span.
        let bad_los_hdr = unsafe { arena_los_hdr.cast::<u8>().add(16).cast::<ObjectHeader>() };
        assert!(!trim_arena.is_active_header(bad_los_hdr));
        assert!(
            trim_arena
                .with_validated_header(bad_los_hdr as usize, |v| Some(v.header()))
                .is_none()
        );

        // 7) Drop with live external LOS allocation exercises `Drop` cleanup & `with_validated_header(ExternalLos)`.
        let ext_arena = Arena::new_with_reserved_bytes(usize::MAX, BLOCK_SIZE).expect("ext");
        let (ext_hdr, is_ext, _) = ext_arena
            .allocate_large(BLOCK_SIZE + 64, 16, BLOCK_SIZE + 64, 1, 1)
            .expect("ext los");
        assert!(is_ext);
        assert!(ext_arena.is_active_header(ext_hdr));
        assert!(
            ext_arena
                .with_validated_header(ext_hdr as usize, |v| Some(v.header()))
                .is_some()
        );
        // SAFETY: `ext_hdr` is valid freshly allocated external LOS storage.
        unsafe {
            (*ext_hdr).init(EXTERNAL_LOS_BIT | LOS_BIT, 0, 0);
        }
        drop(ext_arena);
    }
}
