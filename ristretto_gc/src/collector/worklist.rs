//! Green Tea dual-lane per-worker mark worklists and lock-free FIFO page work stealing.
//!
//! - **Lane 1 (Green Tea 8 KiB Page FIFO Rings)**: each worker slot owns a 256-entry
//!   lock-free FIFO ring buffer of packed [`PageRef`]s (`block_ptr | page_idx`). FIFO order
//!   maximizes accumulation delay so multiple references into the same 8 KiB page coalesce
//!   before scanning; idle workers steal the oldest half from busy peers or batch-pop from
//!   the shared global page overflow queue.
//! - **Lane 2 (Object / Chunk Worklist)**: handles non-page items — Large Object Space (LOS)
//!   objects, incrementally sliced large `ReferenceArray` chunks (`> 512` elements), TAMS
//!   newborn child-trace barriers, and resumable/busy Rust `Gc<T>` (`Trace::trace_step`).

use super::{MarkWork, OldCardSource, lock};
use crate::arena::{BLOCK_MASK, BlockHeader, MARK_PAGES_PER_BLOCK};
use crate::header::ObjectHeader;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

/// Maximum concurrent per-worker FIFO ring slots (up to 8 native GC workers + 8 assisting mutators).
pub(crate) const MAX_WORKER_SLOTS: usize = 16;
/// Capacity of each per-worker Green Tea FIFO page ring (power of two).
const RING_CAP: usize = 256;
const RING_MASK: usize = RING_CAP - 1;
/// Maximum pages stolen or overflowed in a single batch transfer.
const BATCH_TRANSFER_CAP: usize = 64;
/// Minimum `ReferenceArray` length that triggers incremental chunked slicing into Lane 2.
pub(crate) const REF_ARRAY_CHUNK_THRESHOLD: usize = 512;
/// Number of `ReferenceArray` elements scanned per Lane 2 chunk.
pub(crate) const REF_ARRAY_CHUNK_LEN: usize = 512;

/// Packed 8-byte reference to one 8 KiB Green Tea marking page (`page_idx` in `0..8`)
/// inside a 64 KiB-aligned Immix [`BlockHeader`], preserving Rust strict provenance via `map_addr`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub(crate) struct PageRef(*mut u8);

// SAFETY: `PageRef` points into arena-owned 64 KiB blocks that cannot be freed before Sweep.
unsafe impl Send for PageRef {}
// SAFETY: synchronized via atomic per-block bitmaps and queue slots.
unsafe impl Sync for PageRef {}

impl PageRef {
    pub(crate) const NULL: Self = Self(std::ptr::null_mut());

    /// Packs `(block, page_idx)` into a single strict-provenance pointer word.
    #[inline]
    #[must_use]
    pub(crate) fn new(block: *mut BlockHeader, page_idx: usize) -> Self {
        debug_assert!(page_idx < MARK_PAGES_PER_BLOCK);
        debug_assert!((block as usize).is_multiple_of(crate::arena::BLOCK_SIZE));
        Self(block.cast::<u8>().map_addr(|addr| addr | (page_idx & 7)))
    }

    /// Returns `true` if this is the null sentinel.
    #[inline]
    #[must_use]
    pub(crate) fn is_null(self) -> bool {
        self.0.is_null()
    }

    /// Unpacks the 64 KiB-aligned enclosing [`BlockHeader`] pointer with original provenance.
    #[inline]
    #[must_use]
    pub(crate) fn block(self) -> *mut BlockHeader {
        self.0
            .map_addr(|addr| addr & !BLOCK_MASK)
            .cast::<BlockHeader>()
    }

    /// Unpacks the 8 KiB page index (`0..8`) within the block.
    #[inline]
    #[must_use]
    pub(crate) fn page(self) -> usize {
        (self.0 as usize) & 7
    }
}

/// Non-page mark work routed through Lane 2 (LOS objects, chunked large reference arrays,
/// TAMS newborn child scans, resumable/busy Rust `Gc<T>` objects, parallel/bounded dirty
/// old-generation card scans, and incremental allocating-block root scans).
#[derive(Clone, Copy)]
pub(crate) enum ChunkWork {
    /// A single Arena or External LOS object, or a TAMS newborn parent whose children must be traced.
    Object(*mut ObjectHeader),
    /// A bounded slice `[start .. end)` of a large flat JVM `ReferenceArray`.
    RefArraySlice {
        header: *mut ObjectHeader,
        start: u32,
        end: u32,
    },
    /// A resumable Rust `Gc<T>` object (supporting `Trace::trace_step` continuation & `Busy` retry,
    /// plus old-card young-reference retention).
    Rust(MarkWork),
    /// A snapshotted dirty 512 B card inside a live `GEN_OLD` / `GEN_MIXED` Immix block.
    DirtyImmixCard {
        block: *mut BlockHeader,
        card_idx: u16,
    },
    /// A snapshotted dirty 512 B card inside a live `GEN_OLD` Arena LOS span.
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    DirtyLosCard {
        header: *mut ObjectHeader,
        block: *mut BlockHeader,
        card_idx: u32,
    },
    /// A snapshotted dirty `GEN_OLD` External LOS object.
    DirtyExtLos(*mut ObjectHeader),
    /// An incremental 8-word (8 KiB) slice of a pre-TAMS allocating block's `obj_start_bitmap`.
    AllocatingBlock {
        block: *mut BlockHeader,
        word_idx: u8,
    },
    /// One 512-slot [`GlobalRoots`](crate::handles::GlobalRoots) chunk scanned incrementally in Marking.
    GlobalRootChunk { shard_idx: u8, chunk_idx: u16 },
}

// SAFETY: heap pointers live across the mark phase and are synchronized via atomic mark bitmaps.
unsafe impl Send for ChunkWork {}

impl ChunkWork {
    #[inline]
    pub(crate) const fn rust_plain(header: *mut ObjectHeader) -> Self {
        Self::Rust(MarkWork {
            header,
            offset: 0,
            old_source: OldCardSource::None,
            saw_young: false,
        })
    }
}

/// Lock-free single-owner FIFO ring buffer with multi-stealer oldest-half work stealing
/// (Go `runq` / Green Tea page queue algorithm).
#[repr(align(64))]
pub(crate) struct PageFifoRing {
    head: AtomicUsize,
    tail: AtomicUsize,
    buf: [AtomicPtr<u8>; RING_CAP],
}

impl PageFifoRing {
    #[must_use]
    fn new() -> Self {
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            buf: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        }
    }

    /// Returns `true` if the ring currently contains no entries.
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
    }

    /// Clears the ring when the collector has exclusive ownership (cycle start).
    pub(crate) fn clear(&self) {
        self.head.store(0, Ordering::Relaxed);
        self.tail.store(0, Ordering::Relaxed);
    }

    /// Owner pushes `page` onto the FIFO tail. Returns `Err(page)` if full.
    #[inline]
    pub(crate) fn try_push(&self, page: PageRef) -> Result<(), PageRef> {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        if t.wrapping_sub(h) >= RING_CAP {
            return Err(page);
        }
        if let Some(slot) = self.buf.get(t & RING_MASK) {
            slot.store(page.0, Ordering::Relaxed);
        }
        self.tail.store(t.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    /// Owner pops the oldest page from the FIFO head (maximizing Green Tea accumulation delay).
    #[inline]
    pub(crate) fn pop_fifo(&self) -> Option<PageRef> {
        loop {
            let h = self.head.load(Ordering::Acquire);
            let t = self.tail.load(Ordering::Acquire);
            if h == t {
                return None;
            }
            let raw = self
                .buf
                .get(h & RING_MASK)
                .map_or(std::ptr::null_mut(), |s| s.load(Ordering::Relaxed));
            if self
                .head
                .compare_exchange_weak(h, h.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return (!raw.is_null()).then_some(PageRef(raw));
            }
        }
    }

    /// Steals up to half of this ring's oldest entries into `dst`, returning the stolen count.
    ///
    /// When `min_leave > 0` (used when stealing from an actively running peer worker), keeps
    /// at least `min_leave` newest page(s) in the peer's ring so hot pages currently
    /// accumulating Green Tea hits are not stolen prematurely after a single object hit.
    pub(crate) fn steal_oldest_half(&self, dst: &mut [PageRef], min_leave: usize) -> usize {
        if dst.is_empty() {
            return 0;
        }
        loop {
            let h = self.head.load(Ordering::Acquire);
            let t = self.tail.load(Ordering::Acquire);
            let avail = t.wrapping_sub(h);
            if avail <= min_leave {
                return 0;
            }
            let stealable = avail - min_leave;
            let n = (avail / 2).max(1).min(stealable).min(dst.len());
            for (i, out) in dst.iter_mut().take(n).enumerate() {
                let raw = self
                    .buf
                    .get(h.wrapping_add(i) & RING_MASK)
                    .map_or(std::ptr::null_mut(), |s| s.load(Ordering::Relaxed));
                *out = PageRef(raw);
            }
            if self
                .head
                .compare_exchange(h, h.wrapping_add(n), Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return n;
            }
        }
    }
}

/// Shared dual-lane mark work pool owned by [`crate::GarbageCollector`].
pub(crate) struct MarkWorkPool {
    /// Per-worker Green Tea 8 KiB page FIFO rings.
    rings: [PageFifoRing; MAX_WORKER_SLOTS],
    /// Bitmask of currently claimed worker ring slots (`bit i == 1` while slot `i` has an owner).
    claimed_slots: AtomicUsize,
    /// Shared overflow FIFO queue of 8 KiB pages (also target of lock-free SATB & root flushes).
    global_pages: Mutex<VecDeque<PageRef>>,
    /// Lock-free hint avoiding mutex acquisition when `global_pages` is empty.
    global_pages_nonempty: AtomicBool,
    /// Shared Lane 2 queue of LOS objects, chunked `ReferenceArray` slices, and resumable `Gc<T>`.
    global_chunks: Mutex<VecDeque<ChunkWork>>,
    /// Lock-free hint avoiding mutex acquisition when `global_chunks` is empty.
    global_chunks_nonempty: AtomicBool,
}

impl MarkWorkPool {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            rings: std::array::from_fn(|_| PageFifoRing::new()),
            claimed_slots: AtomicUsize::new(0),
            global_pages: Mutex::new(VecDeque::with_capacity(256)),
            global_pages_nonempty: AtomicBool::new(false),
            global_chunks: Mutex::new(VecDeque::with_capacity(256)),
            global_chunks_nonempty: AtomicBool::new(false),
        }
    }

    /// Resets all queues at cycle start (under `step_lock` when no markers are active).
    pub(crate) fn clear(&self) {
        for ring in &self.rings {
            ring.clear();
        }
        lock(&self.global_pages).clear();
        self.global_pages_nonempty.store(false, Ordering::Release);
        lock(&self.global_chunks).clear();
        self.global_chunks_nonempty.store(false, Ordering::Release);
    }

    /// Claims an exclusive worker ring slot (`0..MAX_WORKER_SLOTS`), returning an RAII guard.
    pub(crate) fn claim_worker_slot(&self) -> Option<WorkerSlotGuard<'_>> {
        let mut mask = self.claimed_slots.load(Ordering::Acquire);
        loop {
            let free = !mask & ((1usize << MAX_WORKER_SLOTS) - 1);
            if free == 0 {
                return None;
            }
            let idx = free.trailing_zeros() as usize;
            let bit = 1usize << idx;
            match self.claimed_slots.compare_exchange_weak(
                mask,
                mask | bit,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(WorkerSlotGuard { pool: self, idx }),
                Err(obs) => mask = obs,
            }
        }
    }

    /// Pushes a single Green Tea page to the shared global FIFO queue (used by roots & SATB).
    #[inline]
    pub(crate) fn push_global_page(&self, page: PageRef) {
        if page.is_null() {
            return;
        }
        lock(&self.global_pages).push_back(page);
        self.global_pages_nonempty.store(true, Ordering::Release);
    }

    /// Pushes a batch of Green Tea pages to the shared global FIFO queue in one lock acquisition.
    pub(crate) fn push_global_pages(&self, pages: &[PageRef]) {
        if pages.is_empty() {
            return;
        }
        let mut guard = lock(&self.global_pages);
        for &p in pages {
            if !p.is_null() {
                guard.push_back(p);
            }
        }
        if !guard.is_empty() {
            self.global_pages_nonempty.store(true, Ordering::Release);
        }
    }

    /// Pushes a single Lane 2 chunk item to the global chunk queue.
    #[inline]
    pub(crate) fn push_global_chunk(&self, work: ChunkWork) {
        lock(&self.global_chunks).push_back(work);
        self.global_chunks_nonempty.store(true, Ordering::Release);
    }

    /// Pushes a batch of Lane 2 chunk items to the global chunk queue.
    pub(crate) fn push_global_chunks(&self, items: impl IntoIterator<Item = ChunkWork>) {
        let mut iter = items.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        let mut guard = lock(&self.global_chunks);
        guard.extend(iter);
        if !guard.is_empty() {
            self.global_chunks_nonempty.store(true, Ordering::Release);
        }
    }

    /// Prepends deferred busy items to the front of the global chunk queue.
    pub(crate) fn prepend_global_chunks(&self, items: Vec<ChunkWork>) {
        if items.is_empty() {
            return;
        }
        let mut guard = lock(&self.global_chunks);
        for item in items.into_iter().rev() {
            guard.push_front(item);
        }
        self.global_chunks_nonempty.store(true, Ordering::Release);
    }

    /// Worker `slot_idx` pushes a newly queued 8 KiB page to its local FIFO ring, overflowing
    /// the oldest half to `global_pages` in a single batch if the ring is full.
    #[inline]
    pub(crate) fn push_worker_page(&self, slot_idx: usize, page: PageRef) {
        let Some(ring) = self.rings.get(slot_idx) else {
            self.push_global_page(page);
            return;
        };
        if ring.try_push(page).is_ok() {
            return;
        }
        let mut overflow = [PageRef::NULL; BATCH_TRANSFER_CAP];
        let stolen = ring.steal_oldest_half(&mut overflow, 0);
        if stolen > 0
            && let Some(slice) = overflow.get(..stolen)
        {
            self.push_global_pages(slice);
        }
        if ring.try_push(page).is_err() {
            self.push_global_page(page);
        }
    }

    /// Worker `slot_idx` obtains the next 8 KiB page:
    /// 1. Pop oldest page from own local FIFO ring (zero synchronization).
    /// 2. Batch-refill up to 16 pages from `global_pages`.
    /// 3. Steal oldest half from a peer worker's FIFO ring (round-robin starting at `slot_idx + 1`).
    pub(crate) fn pop_worker_page(&self, slot_idx: usize) -> Option<PageRef> {
        let ring = self.rings.get(slot_idx)?;
        if let Some(page) = ring.pop_fifo() {
            return Some(page);
        }

        // Try batch-popping from global FIFO page queue.
        if self.global_pages_nonempty.load(Ordering::Acquire) {
            let mut batch = [PageRef::NULL; 16];
            let mut taken = 0usize;
            {
                let mut guard = lock(&self.global_pages);
                while taken < batch.len() {
                    let Some(p) = guard.pop_front() else {
                        break;
                    };
                    if let Some(slot) = batch.get_mut(taken) {
                        *slot = p;
                    }
                    taken += 1;
                }
                if guard.is_empty() {
                    self.global_pages_nonempty.store(false, Ordering::Release);
                }
            }
            if taken > 0 {
                let first = batch.first().copied().unwrap_or(PageRef::NULL);
                for &p in batch.get(1..taken).unwrap_or(&[]) {
                    if !p.is_null() && ring.try_push(p).is_err() {
                        self.push_global_page(p);
                    }
                }
                if !first.is_null() {
                    return Some(first);
                }
            }
        }

        // Work stealing: steal oldest half from peer worker FIFO rings.
        // Leave the newest accumulating page untouched on actively claimed peers so
        // Green Tea page coalescing is preserved under high worker counts.
        let claimed = self.claimed_slots.load(Ordering::Acquire);
        let mut stolen_buf = [PageRef::NULL; BATCH_TRANSFER_CAP];
        for offset in 1..MAX_WORKER_SLOTS {
            let peer_idx = (slot_idx + offset) % MAX_WORKER_SLOTS;
            let Some(peer) = self.rings.get(peer_idx) else {
                continue;
            };
            if peer.is_empty() {
                continue;
            }
            let peer_active = (claimed & (1usize << peer_idx)) != 0;
            let min_leave = usize::from(peer_active);
            let n = peer.steal_oldest_half(&mut stolen_buf, min_leave);
            if n > 0 {
                let first = stolen_buf.first().copied().unwrap_or(PageRef::NULL);
                for &p in stolen_buf.get(1..n).unwrap_or(&[]) {
                    if !p.is_null() && ring.try_push(p).is_err() {
                        self.push_global_page(p);
                    }
                }
                if !first.is_null() {
                    return Some(first);
                }
            }
        }
        None
    }

    /// Pops one page from any queue (global first, then stealing from any worker ring).
    /// Used by `Remark`/`RefProcess` drains and fallback assists when all 16 slots are claimed.
    pub(crate) fn pop_any_page(&self) -> Option<PageRef> {
        if self.global_pages_nonempty.load(Ordering::Acquire) {
            let mut guard = lock(&self.global_pages);
            let item = guard.pop_front();
            if guard.is_empty() {
                self.global_pages_nonempty.store(false, Ordering::Release);
            }
            if item.is_some() {
                return item;
            }
        }
        for ring in &self.rings {
            if let Some(page) = ring.pop_fifo() {
                return Some(page);
            }
        }
        None
    }

    /// Pops up to `max_items` Lane 2 chunk items into `dst`.
    pub(crate) fn pop_global_chunks(&self, dst: &mut Vec<ChunkWork>, max_items: usize) -> usize {
        if !self.global_chunks_nonempty.load(Ordering::Acquire) || max_items == 0 {
            return 0;
        }
        let mut guard = lock(&self.global_chunks);
        let mut taken = 0usize;
        while taken < max_items {
            let Some(item) = guard.pop_front() else {
                break;
            };
            dst.push(item);
            taken += 1;
        }
        if guard.is_empty() {
            self.global_chunks_nonempty.store(false, Ordering::Release);
        }
        taken
    }

    /// Returns `true` if there is any pending page or chunk work across all local rings and global queues.
    #[must_use]
    pub(crate) fn has_work(&self) -> bool {
        if self.global_pages_nonempty.load(Ordering::Acquire)
            || self.global_chunks_nonempty.load(Ordering::Acquire)
        {
            return true;
        }
        self.rings.iter().any(|ring| !ring.is_empty())
    }

    /// Atomically verifies all queues & worker rings are empty while transitioning
    /// `active_mark_barriers` (`open_bit -> closed_state`), preventing any concurrent mutator
    /// barrier from publishing stranded work or observing a gap before sweeping.
    pub(crate) fn try_close_when_empty(
        &self,
        active_mark_barriers: &AtomicUsize,
        open_bit: usize,
        closed_state: usize,
    ) -> bool {
        let pages = lock(&self.global_pages);
        let chunks = lock(&self.global_chunks);
        let empty =
            pages.is_empty() && chunks.is_empty() && self.rings.iter().all(PageFifoRing::is_empty);
        if empty
            && active_mark_barriers
                .compare_exchange(open_bit, closed_state, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            self.global_pages_nonempty.store(false, Ordering::Release);
            self.global_chunks_nonempty.store(false, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Strict emptiness check across global queues and all worker rings (used for termination).
    #[must_use]
    pub(crate) fn is_all_empty(&self) -> bool {
        if !lock(&self.global_pages).is_empty() {
            self.global_pages_nonempty.store(true, Ordering::Release);
            return false;
        }
        self.global_pages_nonempty.store(false, Ordering::Release);
        if !lock(&self.global_chunks).is_empty() {
            self.global_chunks_nonempty.store(true, Ordering::Release);
            return false;
        }
        self.global_chunks_nonempty.store(false, Ordering::Release);
        self.rings.iter().all(PageFifoRing::is_empty)
    }
}

/// RAII guard releasing a claimed worker slot back to [`MarkWorkPool`].
pub(crate) struct WorkerSlotGuard<'a> {
    pool: &'a MarkWorkPool,
    idx: usize,
}

impl WorkerSlotGuard<'_> {
    #[inline]
    #[must_use]
    pub(crate) const fn index(&self) -> usize {
        self.idx
    }
}

impl Drop for WorkerSlotGuard<'_> {
    fn drop(&mut self) {
        let bit = 1usize << self.idx;
        self.pool.claimed_slots.fetch_and(!bit, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use std::sync::Arc;
    #[cfg(not(target_family = "wasm"))]
    use std::thread;

    #[test]
    fn page_ref_round_trips_aligned_block_and_page_index() {
        let fake_block = std::ptr::without_provenance_mut::<BlockHeader>(0x0012_0000);
        for page in 0..MARK_PAGES_PER_BLOCK {
            let pr = PageRef::new(fake_block, page);
            assert!(!pr.is_null());
            assert_eq!(pr.block(), fake_block);
            assert_eq!(pr.page(), page);
        }
    }

    #[test]
    fn page_fifo_ring_preserves_fifo_order_and_steals_oldest_half() {
        let ring = PageFifoRing::new();
        for i in 1usize..=10 {
            let blk = std::ptr::without_provenance_mut::<BlockHeader>(i << 16);
            assert!(ring.try_push(PageRef::new(blk, i & 7)).is_ok());
        }
        // Stealing takes oldest half (items 1..=5).
        let mut stolen = [PageRef::NULL; 8];
        let n = ring.steal_oldest_half(&mut stolen, 0);
        assert_eq!(n, 5);
        for (idx, &p) in stolen.iter().take(n).enumerate() {
            let expected_block = std::ptr::without_provenance_mut::<BlockHeader>((idx + 1) << 16);
            assert_eq!(p.block(), expected_block);
        }
        // Remaining items pop in FIFO order (6..=10).
        for expected in 6usize..=10 {
            let p = ring.pop_fifo();
            assert_eq!(
                p.map(PageRef::block),
                Some(std::ptr::without_provenance_mut::<BlockHeader>(
                    expected << 16
                ))
            );
        }
        assert!(ring.is_empty());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn concurrent_work_stealing_conserves_every_page_exactly_once() {
        let pool = Arc::new(MarkWorkPool::new());
        let total_pages: usize = if cfg!(miri) { 128 } else { 2_000 };
        let worker_count: usize = if cfg!(miri) { 2 } else { 4 };
        for i in 1..=total_pages {
            let blk = std::ptr::without_provenance_mut::<BlockHeader>(i << 16);
            pool.push_global_page(PageRef::new(blk, i & 7));
        }

        let consumed = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..worker_count {
            let pool = pool.clone();
            let consumed = consumed.clone();
            handles.push(thread::spawn(move || {
                let slot = pool.claim_worker_slot();
                let mut local = 0usize;
                loop {
                    let next = if let Some(g) = &slot {
                        pool.pop_worker_page(g.index())
                    } else {
                        pool.pop_any_page()
                    };
                    if let Some(_page) = next {
                        local += 1;
                    } else if pool.is_all_empty() {
                        break;
                    } else {
                        thread::yield_now();
                    }
                }
                consumed.fetch_add(local, Ordering::Relaxed);
            }));
        }
        for h in handles {
            let _ = h.join();
        }
        assert_eq!(consumed.load(Ordering::Relaxed), total_pages);
        assert!(pool.is_all_empty());
    }

    #[test]
    fn worklist_edge_cases_ring_overflow_stealing_and_slot_exhaustion() {
        let ring = PageFifoRing::new();
        let mut empty_dst = [];
        assert_eq!(ring.steal_oldest_half(&mut empty_dst, 0), 0);

        let pool = MarkWorkPool::new();
        // Null page push is ignored; empty chunks/pages/prepend are ignored.
        pool.push_global_page(PageRef::NULL);
        pool.push_global_pages(&[]);
        pool.push_global_pages(&[PageRef::NULL]);
        pool.push_global_chunks(Vec::new());
        pool.prepend_global_chunks(Vec::new());
        assert!(pool.is_all_empty());
        assert_eq!(pool.pop_worker_page(MAX_WORKER_SLOTS + 5), None);

        // Exhaust all worker slots to hit `free == 0 => None`.
        let mut guards = Vec::new();
        while let Some(g) = pool.claim_worker_slot() {
            guards.push(g);
        }
        assert!(pool.claim_worker_slot().is_none());
        let first_idx = guards.first().expect("slot 0").index();
        let second_idx = guards.get(1).expect("slot 1").index();

        // Out-of-range worker slot falls back to global queue.
        let p0 = PageRef::new(std::ptr::without_provenance_mut::<BlockHeader>(1 << 16), 0);
        pool.push_worker_page(MAX_WORKER_SLOTS + 5, p0);
        assert_eq!(pool.pop_any_page(), Some(p0));

        // Overflow worker 0's ring (> RING_CAP) to exercise spill to global queue.
        for i in 1..=(RING_CAP + 4) {
            let blk = std::ptr::without_provenance_mut::<BlockHeader>(i << 16);
            pool.push_worker_page(first_idx, PageRef::new(blk, i & 7));
        }

        // Worker 1 pops from global batch (populated by overflow spill).
        assert!(pool.pop_worker_page(second_idx).is_some());
        // Drain global pages completely, then let worker 1 steal directly from worker 0's ring.
        while pool.pop_any_page().is_some() {}
        // Refill worker 0's local ring only (no global pages) so worker 1 steals from peer.
        for i in 1..=8usize {
            let blk = std::ptr::without_provenance_mut::<BlockHeader>(i << 16);
            pool.push_worker_page(first_idx, PageRef::new(blk, i & 7));
        }
        assert!(pool.pop_worker_page(second_idx).is_some());

        // Push a chunk + prepend a chunk and drain remaining pages via pop_any_page.
        let chunk = ChunkWork::Object(std::ptr::null_mut());
        pool.push_global_chunks(vec![chunk]);
        pool.prepend_global_chunks(vec![ChunkWork::Object(std::ptr::null_mut())]);
        let mut chunks = Vec::new();
        assert_eq!(pool.pop_global_chunks(&mut chunks, 4), 2);
        while pool.pop_any_page().is_some() {}
        assert!(pool.is_all_empty());
        // Release slot 0 while keeping slot 1 so stealing with `peer_active == false` (`min_leave == 0`) runs.
        let g0 = guards.remove(0);
        let idx0 = g0.index();
        drop(g0);
        let p_steal = PageRef::new(std::ptr::without_provenance_mut::<BlockHeader>(2 << 16), 1);
        pool.push_worker_page(idx0, p_steal);
        assert_eq!(pool.pop_worker_page(second_idx), Some(p_steal));
        drop(guards);
    }
}
