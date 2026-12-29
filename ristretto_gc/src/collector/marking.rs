//! Green Tea 8 KiB page-oriented concurrent marking and dual-lane work stealing.
//!
//! Marking separates object discovery (`mark_bitmap` / `seen`) from object scanning
//! (`scanned_bitmap` / `scanned`) across 8 KiB sub-block pages (8 pages per 64 KiB Immix block,
//! each spanning one 64-byte cache line of `mark_bitmap` and one cache line of `scanned_bitmap`):
//! - Discovered Immix leaf objects mark both `mark_bitmap` and `scanned_bitmap` inline and
//!   never enqueue a page.
//! - Discovered Immix pointer-bearing objects mark `mark_bitmap` and atomically claim the
//!   per-page `page_queued` bit; only the `0 -> 1` winner enqueues an 8-byte `PageRef` onto
//!   its lock-free per-worker FIFO ring, coalescing sibling hits on the same 8 KiB page.
//! - Popped pages scan `seen & !scanned` strictly in ascending address order for L1/L2
//!   spatial locality and hardware prefetching, routing LOS objects, large `ReferenceArray`
//!   chunks (`> 512` elements), and resumable/busy Rust `Gc<T>` objects through Lane 2.

use super::worklist::{ChunkWork, PageRef, REF_ARRAY_CHUNK_LEN, REF_ARRAY_CHUNK_THRESHOLD};
use super::{
    BarrierState, CollectionKind, CycleStage, GarbageCollector, MARK_BARRIERS_COUNT_MASK,
    MARK_BARRIERS_OPEN, MARK_BARRIERS_SWEEPING, MarkBarrier, MarkWork, OldCardSource,
    TraceProgress, lock,
};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use crate::arena::BLOCK_HEADER_SIZE;
use crate::arena::{
    BLOCK_MASK, BlockHeader, CARD_CLEAN, CARD_DIRTY, CARD_RETAINED, CARD_SIZE, GEN_MIXED, GEN_OLD,
    MARK_PAGE_SHIFT, MARK_WORDS_PER_PAGE,
};
use crate::header::{FlatObjectKind, HEADER_SIZE, HeapRef, ObjectHeader, rust_type_descriptor};
use crate::tlab::current_thread_slot;
use std::cell::Cell;
use std::sync::atomic::{AtomicPtr, Ordering};
#[cfg(not(target_family = "wasm"))]
use std::thread;

thread_local! {
    /// Tracks whether scanning a dirty old-generation card or LOS entry observed any
    /// reference to a still-young object during a minor collection so the card remains
    /// dirty until all referenced young targets are promoted or overwritten.
    static CARD_SCAN_SAW_YOUNG: Cell<bool> = const { Cell::new(false) };

    /// Active worker ring slot index on this thread during parallel Green Tea marking,
    /// allowing Rust `Trace::trace` callbacks to push newly queued 8 KiB pages straight
    /// into the worker's lock-free local FIFO ring.
    static ACTIVE_WORKER_SLOT: Cell<Option<usize>> = const { Cell::new(None) };
}

/// RAII guard binding `ACTIVE_WORKER_SLOT` for the duration of a worker mark step.
struct ActiveSlotBinding(Option<usize>);

impl ActiveSlotBinding {
    fn enter(slot: Option<usize>) -> Self {
        let prev = ACTIVE_WORKER_SLOT
            .try_with(|c| {
                let old = c.get();
                c.set(slot);
                old
            })
            .unwrap_or(None);
        Self(prev)
    }
}

impl Drop for ActiveSlotBinding {
    fn drop(&mut self) {
        let _ = ACTIVE_WORKER_SLOT.try_with(|c| c.set(self.0));
    }
}

/// Outcome of discovering a single object reference during Green Tea marking.
enum MarkOutcome {
    /// Null, old-in-young, G1-TAMS newborn, or already marked in `mark_bitmap`.
    Skipped,
    /// Newly marked leaf object (primitive array or reference-free instance); already marked scanned.
    Leaf,
    /// Newly marked non-leaf Immix object whose 8 KiB page was ALREADY queued (coalesced!).
    Accumulated,
    /// Newly marked non-leaf Immix object that won `page_queued: 0 -> 1` and must enqueue `PageRef`.
    Page(PageRef),
    /// Newly marked non-leaf LOS object routed to Lane 2.
    Chunk(ChunkWork),
}

/// Dirty old-generation cards snapshotted and cleared *before* a mutator handshake,
/// then scanned *after* the handshake completes (asymmetric zero-fence card protocol).
struct DirtyCardSnapshot {
    immix_cards: Vec<(*mut BlockHeader, usize)>,
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    los_cards: Vec<(*mut ObjectHeader, *mut BlockHeader, usize)>,
    external_los: Vec<*mut ObjectHeader>,
}

fn enqueue_dirty_card_snapshot(snapshot: DirtyCardSnapshot, chunks: &mut Vec<ChunkWork>) {
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    let extra = snapshot.immix_cards.len() + snapshot.los_cards.len() + snapshot.external_los.len();
    #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
    let extra = snapshot.immix_cards.len() + snapshot.external_los.len();
    chunks.reserve(extra);
    for (block, card_idx) in snapshot.immix_cards {
        chunks.push(ChunkWork::DirtyImmixCard {
            block,
            card_idx: u16::try_from(card_idx).unwrap_or(u16::MAX),
        });
    }
    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    for (header, block, card_idx) in snapshot.los_cards {
        chunks.push(ChunkWork::DirtyLosCard {
            header,
            block,
            card_idx: u32::try_from(card_idx).unwrap_or(u32::MAX),
        });
    }
    for header in snapshot.external_los {
        chunks.push(ChunkWork::DirtyExtLos(header));
    }
}

impl GarbageCollector {
    #[expect(
        clippy::too_many_lines,
        reason = "root scan coordinates card snapshots, handshake, and worklist seeding"
    )]
    pub(super) fn execute_root_scan(&self, kind: CollectionKind, cycle_id: u64) {
        {
            let cycle = lock(&self.cycle);
            if cycle.stage != CycleStage::RootScan {
                return;
            }
        }
        let phase_start = crate::diagnostics::now();

        // For Young collections, snapshot and clear dirty OLD cards (including `CARD_RETAINED`
        // cards carried over from previous cycles) *before* the handshake so any concurrent
        // mutator write racing the clear is guaranteed to be visible after the handshake
        // synchronizes every mutator (zero StoreLoad fence required on write barriers).
        let dirty_cards =
            (kind == CollectionKind::Young).then(|| self.snapshot_and_clear_old_dirty_cards(true));
        // Snapshot GlobalRoots chunks (all chunks on Full GC, or dirty/young-bearing chunks on
        // Young GC) and clear chunk `dirty` bits *before* the handshake so concurrent inserts
        // either precede the handshake or re-dirty the chunk for `execute_remark`.
        let global_root_chunks = self
            .global_roots
            .snapshot_chunks_for_root_scan(kind == CollectionKind::Full);

        // 1. Asynchronous thread-local handshake across all registered mutators (zero global STW!).
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: `current_attached_slot` is live while current thread's attach guard is active.
                unsafe { &*ptr }
            });
        let mut discovered_roots = Vec::with_capacity(256);
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        self.handshake.execute_handshake_recorded(
            self_slot,
            self.current_alloc_mark_word(),
            self.config.diagnostics,
            self.pause_recorder(),
            |hdr| {
                discovered_roots.push(hdr);
            },
        );
        #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
        self.handshake.execute_handshake(
            self_slot,
            self.current_alloc_mark_word(),
            self.config.diagnostics,
            |hdr| {
                discovered_roots.push(hdr);
            },
        );
        // Every mutator has now synchronized after `satb_active = 1` and had its stack roots
        // scanned. Publish post-RootScan G1-TAMS so all Immix blocks & LOS spans acquired
        // from this point onward are implicitly live (black) and skipped by marking & SATB!
        self.tams_cycle_id.store(cycle_id, Ordering::Release);

        // 2. Push snapshotted GlobalRoots chunks onto Lane 2 so all workers scan global roots
        //    in parallel on native and cooperative Wasm `step()` bounds RootScan latency!
        // 2b. On Young collections, treat all off-heap references held by unloadable classes and
        //     custom class loaders as roots so minor GCs never reclaim young objects referenced
        //     from old unloadable metadata (class unloading runs strictly on Full collections).
        if kind == CollectionKind::Young && self.has_class_unloading_hooks.load(Ordering::Acquire) {
            self.visit_class_unloading_young_roots(&mut discovered_roots);
        }

        // 3. Mark stack/unloadable roots, coalescing Immix roots into 8 KiB Green Tea pages.
        let mut pages = Vec::with_capacity(64);
        let mut chunks = Vec::with_capacity(global_root_chunks.len());
        for (shard_idx, chunk_idx) in global_root_chunks {
            chunks.push(ChunkWork::GlobalRootChunk {
                shard_idx,
                chunk_idx,
            });
        }
        let mut local_marked = 0usize;
        for hdr in discovered_roots {
            self.mark_header_collect(
                hdr,
                kind,
                cycle_id,
                &mut pages,
                &mut chunks,
                &mut local_marked,
            );
        }

        // 4. Enqueue pre-TAMS allocating blocks (implicitly live for reference processing, so
        //    their transitive children in `sweep_blocks` must be retained) onto Lane 2 for
        //    parallel/bounded scanning during `Marking`.
        for blk in self.arena.snapshot_active_blocks() {
            // SAFETY: `blk` is a live arena block (cannot be freed before Sweep).
            let hdr = unsafe { &*blk };
            if hdr.sweep_cycle_id.load(Ordering::Acquire) == cycle_id {
                continue;
            }
            if hdr.tams_cycle_id.load(Ordering::Acquire) >= cycle_id {
                continue;
            }
            if kind == CollectionKind::Young && hdr.generation.load(Ordering::Acquire) == GEN_OLD {
                continue;
            }
            chunks.push(ChunkWork::AllocatingBlock {
                block: blk,
                word_idx: 0,
            });
        }

        // 5. For Young collections, push the pre-handshake dirty card snapshot onto Lane 2 so
        //    all workers scan dirty cards in parallel and Wasm `step()` bounds card scan latency!
        if let Some(snapshot) = dirty_cards {
            enqueue_dirty_card_snapshot(snapshot, &mut chunks);
        }

        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        self.work_pool.push_global_pages(&pages);
        self.work_pool.push_global_chunks(chunks);

        let mut cycle = lock(&self.cycle);
        if cycle.stage == CycleStage::RootScan {
            cycle.cycle_handshakes = cycle.cycle_handshakes.saturating_add(1);
            if let Some(started) = phase_start {
                let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                cycle.root_scan_ns = cycle.root_scan_ns.saturating_add(ns);
                if self.config.diagnostics {
                    self.diagnostics.phase_root_scan.record_ns(ns);
                }
            } else if self.config.diagnostics {
                self.diagnostics.phase_root_scan.record_duration(None);
            }
            cycle.marking_started_at = crate::diagnostics::now();
            cycle.stage = CycleStage::Marking;
            self.cycle_cv.notify_all();
        }
    }

    fn snapshot_and_clear_old_dirty_cards(&self, include_retained: bool) -> DirtyCardSnapshot {
        let mut immix_cards = Vec::new();
        let blocks = self.arena.snapshot_active_blocks();
        for blk in blocks {
            // SAFETY: `blk` is a live block in the arena (blocks are never freed before Sweep).
            let hdr = unsafe { &*blk };
            let generation = hdr.generation.load(Ordering::Acquire);
            if generation != GEN_OLD && generation != GEN_MIXED {
                continue;
            }
            // O(1) fast skip: pure leaf `GEN_OLD` blocks contain zero pointer-bearing objects
            // and can never hold an old-to-young reference!
            if generation == GEN_OLD && !hdr.has_ref_objects.load(Ordering::Acquire) {
                continue;
            }
            // SAFETY: `blk` is a live OLD/MIXED Immix block belonging to this arena.
            unsafe {
                self.arena
                    .snapshot_and_clear_dirty_cards(blk, 1, include_retained, |card_idx| {
                        immix_cards.push((blk, card_idx));
                    });
            }
        }

        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        let los_cards = {
            let mut cards = Vec::new();
            let spans = self.arena.snapshot_arena_los_spans();
            for (span, obj_hdr) in spans {
                // SAFETY: `obj_hdr` sits at `BLOCK_HEADER_SIZE` inside `span.start_block`.
                let blk = unsafe { BlockHeader::from_interior_ptr(obj_hdr.cast::<u8>()) };
                // SAFETY: `blk` is the head block of `span`.
                let blk_ref = unsafe { &*blk };
                if blk_ref.generation.load(Ordering::Acquire) != GEN_OLD
                    || !blk_ref.has_ref_objects.load(Ordering::Acquire)
                {
                    continue;
                }
                // SAFETY: `blk` is the live head block of `span`.
                unsafe {
                    self.arena.snapshot_and_clear_dirty_cards(
                        blk,
                        span.span_blocks,
                        include_retained,
                        |card_idx| {
                            cards.push((obj_hdr, blk, card_idx));
                        },
                    );
                }
            }
            cards
        };

        let external_los: Vec<*mut ObjectHeader> = {
            let los = lock(&self.arena.external_los);
            los.iter()
                .filter_map(|entry| {
                    if entry.generation != GEN_OLD {
                        return None;
                    }
                    // Clear the inline dirty bit before the SeqCst fence and `dirty_card` check so
                    // any concurrent mutator storing a young ref after this point re-enters
                    // `mark_external_los_card`.
                    // SAFETY: `entry.header` is live while `external_los` is held before Sweep.
                    unsafe {
                        (*entry.header)
                            .mark_word
                            .fetch_and(!crate::header::EXTERNAL_LOS_DIRTY_BIT, Ordering::AcqRel);
                    }
                    std::sync::atomic::fence(Ordering::SeqCst);
                    let state = entry.dirty_card.load(Ordering::Acquire);
                    let is_dirty =
                        state == CARD_DIRTY || (include_retained && state == CARD_RETAINED);
                    is_dirty.then(|| {
                        entry.dirty_card.store(CARD_CLEAN, Ordering::Release);
                        entry.header
                    })
                })
                .collect()
        };
        DirtyCardSnapshot {
            immix_cards,
            #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
            los_cards,
            external_los,
        }
    }

    fn scan_dirty_immix_card_into(
        &self,
        blk: *mut BlockHeader,
        card_idx: usize,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) -> usize {
        let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
        let mut scanned_objects = 0usize;
        // SAFETY: `blk` was snapshotted before the handshake and cannot be freed before Sweep.
        unsafe {
            BlockHeader::visit_objects_in_card(blk, card_idx, |obj_hdr| {
                // SAFETY: `obj_hdr` came from `obj_start_bitmap` inside live OLD/MIXED `blk`.
                let obj = &*obj_hdr;
                // In `GEN_MIXED` blocks, a 512 B card (2 lines) may hold both a pinned old
                // line and a recycled young line; only old objects act as remembered-set roots.
                if !obj.is_old() {
                    return;
                }
                scanned_objects += 1;
                if obj.is_rust_gc() {
                    if rust_type_descriptor(obj.type_id).is_some_and(|desc| desc.may_contain_refs) {
                        local_chunks.push(ChunkWork::Rust(MarkWork {
                            header: obj_hdr,
                            offset: 0,
                            old_source: OldCardSource::ImmixCard {
                                block: blk,
                                card_idx,
                            },
                            saw_young: false,
                        }));
                    }
                } else if self
                    .types
                    .get(obj.type_id)
                    .is_some_and(|desc| matches!(desc.kind, FlatObjectKind::ReferenceArray))
                {
                    let len = obj.aux as usize;
                    let obj_off = (obj_hdr as usize) & BLOCK_MASK;
                    let payload_start_off = obj_off + HEADER_SIZE;
                    let card_start_off = card_idx * CARD_SIZE;
                    let card_end_off = card_start_off + CARD_SIZE;
                    let elem_bytes = size_of::<HeapRef>();
                    let start_elem = card_start_off.saturating_sub(payload_start_off) / elem_bytes;
                    let end_elem = card_end_off
                        .saturating_sub(payload_start_off)
                        .div_ceil(elem_bytes)
                        .min(len);
                    self.trace_ref_array_range(
                        obj_hdr,
                        start_elem,
                        end_elem,
                        CollectionKind::Young,
                        cycle_id,
                        worker_slot,
                        local_chunks,
                        local_marked,
                    );
                } else {
                    self.trace_flat_object_into_inner(
                        obj_hdr,
                        CollectionKind::Young,
                        cycle_id,
                        worker_slot,
                        local_chunks,
                        local_marked,
                        false,
                    );
                }
            });
        }
        if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true) {
            // SAFETY: `blk` is a live OLD/MIXED Immix block.
            unsafe {
                self.arena.mark_card_index_retained(blk, card_idx);
            }
        }
        scanned_objects
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    #[expect(
        clippy::too_many_arguments,
        reason = "hot Lane 2 dirty LOS card scanner with SIMD ref scanning into Green Tea rings"
    )]
    fn scan_dirty_los_card_into(
        &self,
        obj_hdr: *mut ObjectHeader,
        blk: *mut BlockHeader,
        card_idx: usize,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) {
        let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
        // SAFETY: `obj_hdr` is a valid live LOS object header.
        let hdr = unsafe { &*obj_hdr };
        if !hdr.is_rust_gc() {
            if let Some(desc) = self.types.get(hdr.type_id)
                && matches!(desc.kind, FlatObjectKind::ReferenceArray)
            {
                // Fast lock-free SIMD slice-only card scan for huge flat reference arrays.
                let len = hdr.aux as usize;
                let card_start_off = card_idx * CARD_SIZE;
                let card_end_off = card_start_off + CARD_SIZE;
                let payload_start_off = BLOCK_HEADER_SIZE + HEADER_SIZE;
                let elem_bytes = size_of::<HeapRef>();
                let start_elem = card_start_off.saturating_sub(payload_start_off) / elem_bytes;
                let end_elem = card_end_off
                    .saturating_sub(payload_start_off)
                    .div_ceil(elem_bytes)
                    .min(len);
                self.trace_ref_array_range(
                    obj_hdr,
                    start_elem,
                    end_elem,
                    CollectionKind::Young,
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                );
            } else {
                self.trace_flat_object_into_inner(
                    obj_hdr,
                    CollectionKind::Young,
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                    false,
                );
            }
        } else if rust_type_descriptor(hdr.type_id).is_some_and(|desc| desc.may_contain_refs) {
            local_chunks.push(ChunkWork::Rust(MarkWork {
                header: obj_hdr,
                offset: 0,
                old_source: OldCardSource::ImmixCard {
                    block: blk,
                    card_idx,
                },
                saw_young: false,
            }));
        }
        if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true) {
            // SAFETY: `blk` is the live head block of an OLD Arena LOS span.
            unsafe {
                self.arena.mark_card_index_retained(blk, card_idx);
            }
        }
    }

    fn scan_dirty_ext_los_into(
        &self,
        obj_hdr: *mut ObjectHeader,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) {
        // SAFETY: `obj_hdr` is a live OLD external LOS header (cannot be freed before Sweep).
        let obj = unsafe { &*obj_hdr };
        if obj.is_rust_gc() {
            if rust_type_descriptor(obj.type_id).is_some_and(|desc| desc.may_contain_refs) {
                local_chunks.push(ChunkWork::Rust(MarkWork {
                    header: obj_hdr,
                    offset: 0,
                    old_source: OldCardSource::ExternalLos(obj_hdr),
                    saw_young: false,
                }));
            }
        } else {
            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
            self.trace_flat_object_into_inner(
                obj_hdr,
                CollectionKind::Young,
                cycle_id,
                worker_slot,
                local_chunks,
                local_marked,
                false,
            );
            if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true) {
                self.arena.mark_external_los_card_retained(obj_hdr);
            }
        }
    }

    fn retain_old_card_if_needed(&self, work: &MarkWork) {
        if !work.saw_young {
            return;
        }
        match work.old_source {
            OldCardSource::None => {}
            OldCardSource::ImmixCard { block, card_idx } => {
                // SAFETY: `block` is a live OLD Immix block during a minor cycle.
                unsafe {
                    self.arena.mark_card_index_retained(block, card_idx);
                }
            }
            OldCardSource::ExternalLos(header) => {
                self.arena.mark_external_los_card_retained(header);
            }
        }
    }

    fn trace_rust_work_step(
        &self,
        work: &mut MarkWork,
        budget: usize,
        kind: CollectionKind,
        cycle_id: u64,
    ) -> TraceProgress {
        if work.header.is_null() {
            return TraceProgress::Complete;
        }
        let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
        // SAFETY: `work.header` is live during marking.
        let hdr = unsafe { &*work.header };
        let progress = if hdr.is_rust_gc() {
            if let Some(desc) = rust_type_descriptor(hdr.type_id)
                && desc.may_contain_refs
            {
                let payload = ObjectHeader::payload_ptr(work.header);
                // SAFETY: `payload` is a live initialized `T`.
                unsafe { (desc.trace_step_fn)(payload, self, work.offset, budget) }
            } else {
                TraceProgress::Complete
            }
        } else {
            self.trace_object_for_cycle(work.header, kind, cycle_id);
            TraceProgress::Complete
        };
        if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(false) {
            work.saw_young = true;
        }
        progress
    }

    /// Scans one Green Tea 8 KiB page (`seen & !scanned`) strictly in ascending address order.
    #[expect(
        clippy::too_many_arguments,
        reason = "hot Green Tea page scanning loop avoids heap-allocating parameter structs"
    )]
    fn scan_page(
        &self,
        page_ref: PageRef,
        kind: CollectionKind,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        deferred: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
        remaining: &mut usize,
        force_complete: bool,
    ) -> bool {
        let blk_ptr = page_ref.block();
        let page_idx = page_ref.page();
        // SAFETY: `blk_ptr` is a live 64 KiB Immix block (cannot be freed before Sweep).
        let blk = unsafe { &*blk_ptr };
        // Clear `page_queued` BEFORE reading `mark_bitmap` (Dekker pair with `try_mark_granule`
        // + `try_enqueue_page`), so any concurrent hit is either scanned here or re-enqueues.
        blk.clear_page_queued(page_idx);

        let base_u8 = blk_ptr.cast::<u8>();
        let mut progressed = false;

        let (diff_words, has_any) = blk.snapshot_page_unscanned(page_idx);
        if !has_any {
            return false;
        }

        for (word_in_page, &word_diff) in diff_words.iter().enumerate() {
            if word_diff == 0 {
                continue;
            }
            if !force_complete && *remaining == 0 {
                // Re-enqueue the page because later words in this 8 KiB page still have unscanned hits.
                if blk.try_enqueue_page(page_idx) {
                    self.push_page_for_worker(worker_slot, page_ref);
                }
                break;
            }
            let mut mask = blk.claim_unscanned_word_from_diff(page_idx, word_in_page, word_diff);
            if mask == 0 {
                continue;
            }
            let word_granule_base = (page_idx * MARK_WORDS_PER_PAGE + word_in_page) * 64;
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let offset = (word_granule_base + bit) << crate::header::GRANULE_SHIFT;
                // SAFETY: `offset` came from `mark_bitmap` inside live Immix block `blk_ptr`.
                let header = unsafe { base_u8.add(offset).cast::<ObjectHeader>() };
                // SAFETY: `header` is live during marking.
                if unsafe { (&*header).is_rust_gc() } {
                    let mut work = MarkWork::plain(header);
                    let budget = if force_complete {
                        self.config.incremental_step_size.max(64)
                    } else {
                        (*remaining).max(1)
                    };
                    match self.trace_rust_work_step(&mut work, budget, kind, cycle_id) {
                        TraceProgress::Complete => {
                            progressed = true;
                            *remaining = remaining.saturating_sub(1);
                        }
                        TraceProgress::Continue(next_off) => {
                            let consumed = next_off.max(1);
                            work.offset = next_off;
                            local_chunks.push(ChunkWork::Rust(work));
                            progressed = true;
                            *remaining = remaining.saturating_sub(consumed);
                        }
                        TraceProgress::Busy => {
                            if force_complete && !crate::cell::has_guards() {
                                self.trace_object_for_cycle(header, kind, cycle_id);
                                progressed = true;
                            } else {
                                deferred.push(ChunkWork::Rust(work));
                            }
                            *remaining = remaining.saturating_sub(1);
                        }
                    }
                } else {
                    self.trace_flat_object_into(
                        header,
                        kind,
                        cycle_id,
                        worker_slot,
                        local_chunks,
                        local_marked,
                    );
                    progressed = true;
                    *remaining = remaining.saturating_sub(1);
                }
            }
        }
        progressed
    }

    #[inline]
    fn push_page_for_worker(&self, worker_slot: Option<usize>, page: PageRef) {
        if let Some(slot) = worker_slot {
            self.work_pool.push_worker_page(slot, page);
        } else {
            self.work_pool.push_global_page(page);
        }
    }

    /// Processes a single Lane 2 chunk item (LOS object, `ReferenceArray` slice, or resumable Rust `Gc<T>`).
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "hot Lane 2 mark dispatch loop across LOS, sliced ReferenceArrays, and resumable Rust objects"
    )]
    fn process_chunk_work(
        &self,
        item: ChunkWork,
        kind: CollectionKind,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        deferred: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
        remaining: &mut usize,
        force_complete: bool,
    ) -> bool {
        match item {
            ChunkWork::Object(header) => {
                if header.is_null() {
                    return false;
                }
                // SAFETY: `header` is live during marking.
                if unsafe { (&*header).is_rust_gc() } {
                    let mut work = MarkWork::plain(header);
                    let budget = if force_complete {
                        self.config.incremental_step_size.max(64)
                    } else {
                        (*remaining).max(1)
                    };
                    match self.trace_rust_work_step(&mut work, budget, kind, cycle_id) {
                        TraceProgress::Complete => {
                            *remaining = remaining.saturating_sub(1);
                            true
                        }
                        TraceProgress::Continue(next_off) => {
                            let consumed = next_off.max(1);
                            work.offset = next_off;
                            local_chunks.push(ChunkWork::Rust(work));
                            *remaining = remaining.saturating_sub(consumed);
                            true
                        }
                        TraceProgress::Busy => {
                            if force_complete && !crate::cell::has_guards() {
                                self.trace_object_for_cycle(header, kind, cycle_id);
                                *remaining = remaining.saturating_sub(1);
                                true
                            } else {
                                deferred.push(ChunkWork::Rust(work));
                                *remaining = remaining.saturating_sub(1);
                                false
                            }
                        }
                    }
                } else {
                    self.trace_flat_object_into(
                        header,
                        kind,
                        cycle_id,
                        worker_slot,
                        local_chunks,
                        local_marked,
                    );
                    *remaining = remaining.saturating_sub(1);
                    true
                }
            }
            ChunkWork::RefArraySlice { header, start, end } => {
                self.trace_ref_array_range(
                    header,
                    start as usize,
                    end as usize,
                    kind,
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                );
                let count = (end.saturating_sub(start) as usize).max(1);
                *remaining = remaining.saturating_sub(count.min(64));
                true
            }
            ChunkWork::Rust(mut work) => {
                let prev_offset = work.offset;
                let budget = if force_complete {
                    self.config.incremental_step_size.max(64)
                } else {
                    (*remaining).max(1)
                };
                match self.trace_rust_work_step(&mut work, budget, kind, cycle_id) {
                    TraceProgress::Complete => {
                        self.retain_old_card_if_needed(&work);
                        *remaining = remaining.saturating_sub(1);
                        true
                    }
                    TraceProgress::Continue(next_off) => {
                        let consumed = next_off.saturating_sub(prev_offset).max(1);
                        work.offset = next_off;
                        local_chunks.push(ChunkWork::Rust(work));
                        *remaining = remaining.saturating_sub(consumed);
                        true
                    }
                    TraceProgress::Busy => {
                        if force_complete && !crate::cell::has_guards() {
                            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                            self.trace_object_for_cycle(work.header, kind, cycle_id);
                            if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(false) {
                                work.saw_young = true;
                            }
                            self.retain_old_card_if_needed(&work);
                            *remaining = remaining.saturating_sub(1);
                            true
                        } else {
                            deferred.push(ChunkWork::Rust(work));
                            *remaining = remaining.saturating_sub(1);
                            false
                        }
                    }
                }
            }
            ChunkWork::DirtyImmixCard { block, card_idx } => {
                let scanned = self.scan_dirty_immix_card_into(
                    block,
                    usize::from(card_idx),
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                );
                *remaining = remaining.saturating_sub(scanned.max(4));
                true
            }
            #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
            ChunkWork::DirtyLosCard {
                header,
                block,
                card_idx,
            } => {
                self.scan_dirty_los_card_into(
                    header,
                    block,
                    card_idx as usize,
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                );
                *remaining = remaining.saturating_sub(8);
                true
            }
            ChunkWork::DirtyExtLos(header) => {
                self.scan_dirty_ext_los_into(
                    header,
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                );
                *remaining = remaining.saturating_sub(8);
                true
            }
            ChunkWork::AllocatingBlock { block, word_idx } => {
                // SAFETY: `block` is a live pre-TAMS allocating arena block (cannot be swept).
                let hdr = unsafe { &*block };
                let start_word = usize::from(word_idx);
                let end_word = (start_word + MARK_WORDS_PER_PAGE).min(hdr.obj_start_bitmap.len());
                let mut found = 0usize;
                for w in start_word..end_word {
                    let Some(word) = hdr.obj_start_bitmap.get(w) else {
                        break;
                    };
                    let mut starts = word.load(Ordering::Acquire);
                    while starts != 0 {
                        let bit = starts.trailing_zeros() as usize;
                        starts &= starts - 1;
                        let offset = (w * 64 + bit) << crate::header::GRANULE_SHIFT;
                        // SAFETY: published object-start bits identify initialized headers.
                        let obj_hdr =
                            unsafe { block.cast::<u8>().add(offset).cast::<ObjectHeader>() };
                        self.mark_header_for_worker(
                            obj_hdr,
                            kind,
                            cycle_id,
                            worker_slot,
                            local_chunks,
                            local_marked,
                        );
                        found += 1;
                    }
                }
                if end_word < hdr.obj_start_bitmap.len() {
                    local_chunks.push(ChunkWork::AllocatingBlock {
                        block,
                        word_idx: u8::try_from(end_word).unwrap_or(u8::MAX),
                    });
                }
                *remaining = remaining.saturating_sub(found.max(2));
                true
            }
            ChunkWork::GlobalRootChunk {
                shard_idx,
                chunk_idx,
            } => {
                let visited = self.global_roots.visit_chunk(
                    usize::from(shard_idx),
                    usize::from(chunk_idx),
                    |obj_hdr| {
                        self.mark_header_for_worker(
                            obj_hdr,
                            kind,
                            cycle_id,
                            worker_slot,
                            local_chunks,
                            local_marked,
                        );
                    },
                );
                *remaining = remaining.saturating_sub(visited.max(32));
                true
            }
        }
    }

    /// Executes one bounded parallel Green Tea marking step using a claimed per-worker FIFO ring
    /// and Lane 2 object/chunk queue, transitioning to `Remark` once all workers & lanes drain.
    pub(super) fn execute_mark_step_parallel(&self, kind: CollectionKind, cycle_id: u64) {
        let slot_guard = self.work_pool.claim_worker_slot();
        let worker_slot = slot_guard
            .as_ref()
            .map(super::worklist::WorkerSlotGuard::index);
        let binding = ActiveSlotBinding::enter(worker_slot);

        let mut remaining = self.config.incremental_step_size.max(8);
        let mut local_chunks: Vec<ChunkWork> = Vec::new();
        let mut deferred: Vec<ChunkWork> = Vec::new();
        let mut local_marked = 0usize;
        let mut local_pages_scanned = 0usize;

        while remaining > 0 {
            let next_page = if let Some(slot) = worker_slot {
                self.work_pool.pop_worker_page(slot)
            } else {
                self.work_pool.pop_any_page()
            };
            if let Some(page_ref) = next_page {
                local_pages_scanned += 1;
                let _ = self.scan_page(
                    page_ref,
                    kind,
                    cycle_id,
                    worker_slot,
                    &mut local_chunks,
                    &mut deferred,
                    &mut local_marked,
                    &mut remaining,
                    false,
                );
                // Publish excess chunk work so peer workers can steal large array slices immediately.
                if local_chunks.len() > 16 {
                    let split = local_chunks.len() / 2;
                    self.work_pool
                        .push_global_chunks(local_chunks.drain(..split));
                }
                continue;
            }
            if local_chunks.is_empty() {
                let _ = self.work_pool.pop_global_chunks(&mut local_chunks, 16);
            }
            if let Some(chunk) = local_chunks.pop() {
                let _ = self.process_chunk_work(
                    chunk,
                    kind,
                    cycle_id,
                    worker_slot,
                    &mut local_chunks,
                    &mut deferred,
                    &mut local_marked,
                    &mut remaining,
                    false,
                );
                // Publish excess chunk work so peer workers immediately steal sliced arrays & cards.
                if local_chunks.len() > 16 {
                    let split = local_chunks.len() / 2;
                    self.work_pool
                        .push_global_chunks(local_chunks.drain(..split));
                }
                continue;
            }
            break;
        }

        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !deferred.is_empty() {
            self.work_pool.prepend_global_chunks(deferred);
        }
        if !local_chunks.is_empty() {
            self.work_pool.push_global_chunks(local_chunks);
        }
        drop(binding);
        drop(slot_guard);

        let mut cycle = lock(&self.cycle);
        cycle.cycle_pages_scanned = cycle
            .cycle_pages_scanned
            .saturating_add(local_pages_scanned);
        cycle.active_markers = cycle.active_markers.saturating_sub(1);
        if cycle.stage == CycleStage::Marking
            && cycle.active_markers == 0
            && self.work_pool.is_all_empty()
        {
            if let Some(started) = cycle.marking_started_at.take() {
                let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                cycle.marking_ns = cycle.marking_ns.saturating_add(ns);
                if self.config.diagnostics {
                    self.diagnostics.phase_marking.record_ns(ns);
                }
            } else if self.config.diagnostics {
                self.diagnostics.phase_marking.record_duration(None);
            }
            cycle.stage = CycleStage::Remark;
            self.cycle_cv.notify_all();
        }
    }

    pub(super) fn execute_remark(&self, kind: CollectionKind, cycle_id: u64) {
        let phase_start = crate::diagnostics::now();
        // For Young collections, snapshot and clear ONLY cards newly dirtied by mutators during
        // `Marking` (`include_retained = false`), skipping `CARD_RETAINED` cards already scanned.
        let dirty_cards =
            (kind == CollectionKind::Young).then(|| self.snapshot_and_clear_old_dirty_cards(false));

        // Second asynchronous handshake drains any remaining mutator SATB buffers and
        // updates any newly registered roots before closing marking!
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: active thread's attach guard keeps slot alive.
                unsafe { &*ptr }
            });
        let mut satb_roots = Vec::new();
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        self.handshake.execute_handshake_recorded(
            self_slot,
            self.current_alloc_mark_word(),
            self.config.diagnostics,
            self.pause_recorder(),
            |hdr| {
                satb_roots.push(hdr);
            },
        );
        #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
        self.handshake.execute_handshake(
            self_slot,
            self.current_alloc_mark_word(),
            self.config.diagnostics,
            |hdr| {
                satb_roots.push(hdr);
            },
        );
        // Re-scan only GlobalRoots chunks dirtied (or freshly allocated) since RootScan.
        self.global_roots.visit_dirty_chunks(|hdr| {
            satb_roots.push(hdr);
        });
        if kind == CollectionKind::Young && self.has_class_unloading_hooks.load(Ordering::Acquire) {
            self.visit_class_unloading_young_roots(&mut satb_roots);
        }
        let mut pages = Vec::new();
        let mut chunks = Vec::new();
        let mut local_marked = 0usize;
        for hdr in satb_roots {
            self.mark_header_collect(
                hdr,
                kind,
                cycle_id,
                &mut pages,
                &mut chunks,
                &mut local_marked,
            );
        }
        // For Young collections, push pre-handshake dirty cards onto Lane 2 before draining.
        if let Some(snapshot) = dirty_cards {
            enqueue_dirty_card_snapshot(snapshot, &mut chunks);
        }
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        self.work_pool.push_global_pages(&pages);
        self.work_pool.push_global_chunks(chunks);
        // Drain transitive closure from remark roots & dirty cards without deadlocking on busy locks.
        if !self.drain_mark_queue(kind, cycle_id, false) {
            return;
        }
        // Converge JLS §12.7 conditional class/loader reachability fixpoint on Full GC.
        if !self.drain_class_unloading_fixpoint(kind, cycle_id, false) {
            return;
        }

        let mut cycle = lock(&self.cycle);
        cycle.cycle_handshakes = cycle.cycle_handshakes.saturating_add(1);
        if let Some(started) = phase_start {
            let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            cycle.remark_ns = cycle.remark_ns.saturating_add(ns);
            if self.config.diagnostics {
                self.diagnostics.phase_remark.record_ns(ns);
            }
        } else if self.config.diagnostics {
            self.diagnostics.phase_remark.record_duration(None);
        }
        if cycle.stage == CycleStage::Remark {
            cycle.stage = CycleStage::RefProcess;
        }
    }

    pub(super) fn drain_mark_queue(
        &self,
        kind: CollectionKind,
        cycle_id: u64,
        force_complete: bool,
    ) -> bool {
        let mut local_chunks: Vec<ChunkWork> = Vec::new();
        let mut local_marked = 0usize;
        let mut local_pages_scanned = 0usize;
        let mut result = true;

        loop {
            let mut deferred: Vec<ChunkWork> = Vec::new();
            let mut progressed = false;

            while let Some(page_ref) = self.work_pool.pop_any_page() {
                local_pages_scanned += 1;
                let mut budget = usize::MAX;
                if self.scan_page(
                    page_ref,
                    kind,
                    cycle_id,
                    None,
                    &mut local_chunks,
                    &mut deferred,
                    &mut local_marked,
                    &mut budget,
                    force_complete,
                ) {
                    progressed = true;
                }
            }

            let _ = self.work_pool.pop_global_chunks(&mut local_chunks, 256);
            while let Some(chunk) = local_chunks.pop() {
                let mut budget = self.config.incremental_step_size.max(64);
                if self.process_chunk_work(
                    chunk,
                    kind,
                    cycle_id,
                    None,
                    &mut local_chunks,
                    &mut deferred,
                    &mut local_marked,
                    &mut budget,
                    force_complete,
                ) {
                    progressed = true;
                }
                // Drain any newly discovered 8 KiB pages promptly for cache locality.
                while let Some(page_ref) = self.work_pool.pop_any_page() {
                    local_pages_scanned += 1;
                    let mut p_budget = usize::MAX;
                    if self.scan_page(
                        page_ref,
                        kind,
                        cycle_id,
                        None,
                        &mut local_chunks,
                        &mut deferred,
                        &mut local_marked,
                        &mut p_budget,
                        force_complete,
                    ) {
                        progressed = true;
                    }
                }
            }

            if !deferred.is_empty() {
                self.work_pool.prepend_global_chunks(deferred);
                if !progressed {
                    result = false;
                    break;
                }
            } else if self.work_pool.is_all_empty() {
                break;
            }
        }

        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if local_pages_scanned > 0
            && let Ok(mut cycle) = self.cycle.try_lock()
        {
            cycle.cycle_pages_scanned = cycle
                .cycle_pages_scanned
                .saturating_add(local_pages_scanned);
        }
        result
    }

    /// Returns true if a non-external-LOS `hdr` is live for `cycle_id` (marked, old during Young,
    /// or G1-TAMS newborn).
    pub(super) fn is_live_for_cycle_non_external(
        hdr: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
    ) -> bool {
        if hdr.is_null() {
            return false;
        }
        // SAFETY: `hdr` belongs to an active Immix block or Arena LOS span.
        let obj = unsafe { &*hdr };
        if kind == CollectionKind::Young && obj.is_old() {
            return true;
        }
        if !obj.is_los() {
            // SAFETY: non-LOS object resides inside a 64 KiB Immix block.
            let blk = unsafe { &*BlockHeader::from_interior_ptr(hdr.cast::<u8>()) };
            let offset = (hdr as usize) & BLOCK_MASK;
            return blk.sweep_cycle_id.load(Ordering::Acquire) != cycle_id
                || blk.is_granule_marked(offset);
        }
        // Arena LOS span head block (`sweep_cycle_id` holds `born_cycle_id`).
        // SAFETY: Arena LOS header lives at `BLOCK_HEADER_SIZE` inside its head block.
        let blk = unsafe { &*BlockHeader::from_interior_ptr(hdr.cast::<u8>()) };
        blk.sweep_cycle_id.load(Ordering::Acquire) >= cycle_id
            || blk.tams_cycle_id.load(Ordering::Acquire) >= cycle_id
            || blk.los_marked_cycle_id.load(Ordering::Acquire) == cycle_id
    }

    /// Returns true if `hdr` is live for `cycle_id` (marked, old during Young, or G1-TAMS newborn).
    pub(super) fn is_live_for_cycle(
        &self,
        hdr: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
    ) -> bool {
        if hdr.is_null() {
            return false;
        }
        // SAFETY: `hdr` has not been swept yet during `RefProcess`.
        let obj = unsafe { &*hdr };
        if obj.is_external_los() {
            if kind == CollectionKind::Young && obj.is_old() {
                return true;
            }
            return self.arena.is_external_los_live(hdr, cycle_id);
        }
        Self::is_live_for_cycle_non_external(hdr, kind, cycle_id)
    }

    #[inline]
    pub(crate) fn enqueue_mark_root(&self, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        let kind = if self.active_kind.load(Ordering::Acquire) != 0 {
            CollectionKind::Full
        } else {
            CollectionKind::Young
        };
        let cycle_id = self.active_cycle_id.load(Ordering::Acquire);
        if cycle_id == 0 {
            return;
        }
        self.mark_header(header, kind, cycle_id);
    }

    /// Marks `header` from a mutator safepoint poll only while GC marking barriers are open
    /// (`RootScan`, `Marking`, `Remark`), preventing fence handshakes or stale polls from
    /// mutating bitmaps/worklists during `Idle`, `Preparing`, `RefProcess`, or `Sweeping`.
    #[inline]
    pub(crate) fn enqueue_mark_root_if_marking(&self, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        let Some(_barrier) = self.begin_mark_barrier() else {
            return;
        };
        self.enqueue_mark_root(header);
    }

    #[inline]
    pub(crate) fn mark_header_if_same_heap(
        &self,
        header: *mut ObjectHeader,
        owner_collector: &*const Self,
    ) {
        // Tracing the final queued work must still follow children after reference
        // processing closes SATB. The flag gates mutator barriers, not traversal
        // of the collector's already admitted mark work.
        if header.is_null() {
            return;
        }
        if !owner_collector.is_null() && !std::ptr::eq(*owner_collector, self) {
            return;
        }
        self.enqueue_mark_root(header);
    }

    /// Enqueues a newly allocated object (which may live in a G1-TAMS-protected block/LOS span)
    /// directly onto Lane 2 when concurrent marking is active, guaranteeing its outgoing
    /// references into sweepable blocks are traced without being filtered by TAMS.
    #[inline]
    pub(super) fn enqueue_trace_children_if_active(&self, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        let Some(_barrier) = self.begin_mark_barrier() else {
            return;
        };
        if self.active_cycle_id.load(Ordering::Acquire) == 0 {
            return;
        }
        // SAFETY: `header` is freshly allocated and live.
        let work = if unsafe { (&*header).is_rust_gc() } {
            ChunkWork::rust_plain(header)
        } else {
            ChunkWork::Object(header)
        };
        self.work_pool.push_global_chunk(work);
    }

    pub(super) fn mark_header(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
    ) {
        let mut local_marked = 0usize;
        let outcome = self.mark_header_one(header, kind, cycle_id, &mut local_marked);
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        match outcome {
            MarkOutcome::Skipped | MarkOutcome::Leaf | MarkOutcome::Accumulated => {}
            MarkOutcome::Page(page_ref) => {
                let active_slot = ACTIVE_WORKER_SLOT.try_with(Cell::get).ok().flatten();
                self.push_page_for_worker(active_slot, page_ref);
            }
            MarkOutcome::Chunk(chunk) => {
                self.work_pool.push_global_chunk(chunk);
            }
        }
    }

    #[inline]
    fn mark_header_collect(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
        pages: &mut Vec<PageRef>,
        chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) {
        match self.mark_header_one(header, kind, cycle_id, local_marked) {
            MarkOutcome::Skipped | MarkOutcome::Leaf | MarkOutcome::Accumulated => {}
            MarkOutcome::Page(page_ref) => pages.push(page_ref),
            MarkOutcome::Chunk(chunk) => chunks.push(chunk),
        }
    }

    #[inline]
    fn mark_header_for_worker(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) {
        match self.mark_header_one(header, kind, cycle_id, local_marked) {
            MarkOutcome::Skipped | MarkOutcome::Leaf | MarkOutcome::Accumulated => {}
            MarkOutcome::Page(page_ref) => self.push_page_for_worker(worker_slot, page_ref),
            MarkOutcome::Chunk(chunk) => local_chunks.push(chunk),
        }
    }

    /// Marks the defining `java.lang.Class` mirror (and array base component mirror) of an
    /// unloadable class when any live instance or array of that type is marked during Full GC.
    /// Deduplicated to O(1) per class per cycle via `mirror_marked_cycle_id`.
    #[inline]
    fn mark_unloadable_type_mirrors(
        &self,
        entry: &crate::header::CompiledTypeEntry,
        kind: CollectionKind,
        cycle_id: u64,
    ) {
        if kind == CollectionKind::Full
            && entry.is_unloadable.load(Ordering::Relaxed)
            && entry.mirror_marked_cycle_id.load(Ordering::Relaxed) != cycle_id
            && entry
                .mirror_marked_cycle_id
                .swap(cycle_id, Ordering::AcqRel)
                != cycle_id
        {
            let mirror = entry.mirror_header.load(Ordering::Acquire);
            if !mirror.is_null() {
                self.mark_header(mirror, kind, cycle_id);
            }
            let base_mirror = entry.base_mirror_header.load(Ordering::Acquire);
            if !base_mirror.is_null() && base_mirror != mirror {
                self.mark_header(base_mirror, kind, cycle_id);
            }
        }
    }

    /// Marks a single header in Green Tea `mark_bitmap` (`seen`) for `cycle_id`,
    /// coalescing non-leaf Immix objects onto their 8 KiB marking page and marking leaf objects
    /// immediately scanned so page scans skip them without touching their headers.
    #[inline]
    fn mark_header_one(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
        local_marked: &mut usize,
    ) -> MarkOutcome {
        if header.is_null() {
            return MarkOutcome::Skipped;
        }
        // SAFETY: `header` is a reachable managed object pointer.
        let hdr = unsafe { &*header };
        if kind == CollectionKind::Young {
            if hdr.is_old() {
                return MarkOutcome::Skipped;
            }
            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(true));
        }

        let is_los = hdr.is_los();
        let immix_blk_and_off: Option<(*mut BlockHeader, usize)> = if !is_los {
            // SAFETY: non-LOS object sits in a 64 KiB-aligned Immix block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is valid while `header` is reachable.
            let blk_ref = unsafe { &*blk };
            // G1-TAMS: blocks acquired strictly after RootScan completed for `cycle_id` are
            // implicitly live (black) and cannot hold the sole reference to an unmarked object.
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id {
                return MarkOutcome::Skipped;
            }
            let offset = (header as usize) & BLOCK_MASK;
            if !blk_ref.try_mark_granule(offset) {
                return MarkOutcome::Skipped;
            }
            Some((blk, offset))
        } else if hdr.is_external_los() {
            if !self.arena.try_mark_external_los(header, cycle_id) {
                return MarkOutcome::Skipped;
            }
            None
        } else {
            // Arena LOS span head block.
            // SAFETY: Arena LOS header lives at `BLOCK_HEADER_SIZE` inside its head block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is the valid head block of this LOS span.
            let blk_ref = unsafe { &*blk };
            // G1-TAMS: LOS objects born after RootScan completed for `cycle_id` are implicitly
            // live (black) and need neither marking nor tracing.
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id {
                return MarkOutcome::Skipped;
            }
            if blk_ref.los_marked_cycle_id.swap(cycle_id, Ordering::AcqRel) == cycle_id {
                return MarkOutcome::Skipped;
            }
            None
        };

        *local_marked += 1;

        // Compute object size & charged bytes + whether it may have outgoing edges (100% lock-free!).
        let is_rust = hdr.is_rust_gc();
        let (total_size, charged_bytes, may_have_refs) = if is_rust {
            if let Some(desc) = rust_type_descriptor(hdr.type_id) {
                let charged = if hdr.aux != 0 || desc.payload_size == 0 {
                    hdr.aux as usize
                } else {
                    desc.payload_size
                };
                (desc.total_size, charged, desc.may_contain_refs)
            } else {
                (HEADER_SIZE, HEADER_SIZE, false)
            }
        } else if let Some(entry) = self.types.get_compiled(hdr.type_id) {
            self.mark_unloadable_type_mirrors(entry, kind, cycle_id);
            let sz = entry.descriptor.total_alloc_size_from_header(hdr);
            let refs = match entry.descriptor.kind {
                FlatObjectKind::Instance => !entry.is_leaf,
                FlatObjectKind::ReferenceArray => hdr.aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (sz, sz, refs)
        } else {
            (HEADER_SIZE, HEADER_SIZE, false)
        };

        if let Some((blk, offset)) = immix_blk_and_off {
            // SAFETY: `blk` is valid while `header` is reachable.
            let blk_ref = unsafe { &*blk };
            if blk_ref.sweep_cycle_id.load(Ordering::Acquire) == cycle_id {
                blk_ref.mark_lines(offset, total_size);
                blk_ref.set_object_start(offset);
                blk_ref.record_marked_object(charged_bytes);
            }
            if !may_have_refs {
                // Leaf fast path: mark granule scanned immediately so its 8 KiB page is never queued!
                blk_ref.mark_granule_scanned(offset);
                return MarkOutcome::Leaf;
            }
            if !blk_ref.has_ref_objects.load(Ordering::Relaxed) {
                blk_ref.has_ref_objects.store(true, Ordering::Relaxed);
            }
            let page_idx = offset >> MARK_PAGE_SHIFT;
            if blk_ref.try_enqueue_page(page_idx) {
                return MarkOutcome::Page(PageRef::new(blk, page_idx));
            }
            return MarkOutcome::Accumulated;
        }

        if !may_have_refs {
            return MarkOutcome::Leaf;
        }
        if !hdr.is_external_los() {
            // Mark Arena LOS head block as pointer-bearing so Young GC scans its dirty cards.
            // SAFETY: Arena LOS header sits at `BLOCK_HEADER_SIZE` inside its head block.
            let blk_ref = unsafe { &*BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            if !blk_ref.has_ref_objects.load(Ordering::Relaxed) {
                blk_ref.has_ref_objects.store(true, Ordering::Relaxed);
            }
        }
        if is_rust {
            MarkOutcome::Chunk(ChunkWork::rust_plain(header))
        } else {
            MarkOutcome::Chunk(ChunkWork::Object(header))
        }
    }

    fn trace_object_for_cycle(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
    ) {
        if header.is_null() {
            return;
        }
        // SAFETY: `header` is live during marking.
        let hdr = unsafe { &*header };
        if hdr.is_rust_gc() {
            if let Some(desc) = rust_type_descriptor(hdr.type_id)
                && desc.may_contain_refs
            {
                let payload = ObjectHeader::payload_ptr(header);
                // SAFETY: `payload` is a live initialized `T`.
                unsafe {
                    (desc.trace_fn)(payload, self);
                }
            }
            return;
        }
        let active_slot = ACTIVE_WORKER_SLOT.try_with(Cell::get).ok().flatten();
        let mut local_chunks = Vec::new();
        let mut local_marked = 0usize;
        self.trace_flat_object_into(
            header,
            kind,
            cycle_id,
            active_slot,
            &mut local_chunks,
            &mut local_marked,
        );
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        self.work_pool.push_global_chunks(local_chunks);
    }

    #[inline]
    fn trace_flat_object_into(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) {
        self.trace_flat_object_into_inner(
            header,
            kind,
            cycle_id,
            worker_slot,
            local_chunks,
            local_marked,
            true,
        );
    }

    #[inline]
    #[expect(
        clippy::too_many_arguments,
        reason = "hot flat object scanner shared between Green Tea marking and dirty-card scanning"
    )]
    fn trace_flat_object_into_inner(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
        allow_slice: bool,
    ) {
        // SAFETY: `header` is a live non-Rust flat JVM object during marking.
        let hdr = unsafe { &*header };
        let Some(entry) = self.types.get_compiled(hdr.type_id) else {
            return;
        };
        let desc = &entry.descriptor;
        match desc.kind {
            FlatObjectKind::Instance => {
                if entry.is_leaf {
                    return;
                }
                if !entry.has_overflow_refs {
                    // Fast Green Tea inline 64-word pointer-bitmap kernel (zero ref_offsets indirection!).
                    let payload_words =
                        ObjectHeader::payload_ptr(header).cast::<AtomicPtr<ObjectHeader>>();
                    // SAFETY: `entry.ref_word_bitmap` bits identify validated `HeapRef`-aligned ref fields.
                    unsafe {
                        crate::simd::scan_instance_ref_bitmap(
                            payload_words,
                            entry.ref_word_bitmap,
                            |child| {
                                self.mark_header_for_worker(
                                    child,
                                    kind,
                                    cycle_id,
                                    worker_slot,
                                    local_chunks,
                                    local_marked,
                                );
                            },
                        );
                    }
                    return;
                }
                let skip_referent = desc.reference_kind.is_some();
                let base = header.cast::<u8>();
                for &off in &desc.ref_offsets {
                    if skip_referent && off == desc.referent_offset {
                        continue;
                    }
                    // SAFETY: `off` is a validated reference field offset inside this instance.
                    let slot =
                        unsafe { &*base.add(off as usize).cast::<AtomicPtr<ObjectHeader>>() };
                    let child = slot.load(Ordering::Acquire);
                    if !child.is_null() {
                        self.mark_header_for_worker(
                            child,
                            kind,
                            cycle_id,
                            worker_slot,
                            local_chunks,
                            local_marked,
                        );
                    }
                }
            }
            FlatObjectKind::ReferenceArray => {
                let len = hdr.aux as usize;
                if !allow_slice || len <= REF_ARRAY_CHUNK_THRESHOLD {
                    self.trace_ref_array_range(
                        header,
                        0,
                        len,
                        kind,
                        cycle_id,
                        worker_slot,
                        local_chunks,
                        local_marked,
                    );
                } else {
                    // Scan the first chunk inline and slice remaining ranges onto Lane 2 for
                    // parallel work stealing and bounded incremental Wasm steps.
                    self.trace_ref_array_range(
                        header,
                        0,
                        REF_ARRAY_CHUNK_LEN,
                        kind,
                        cycle_id,
                        worker_slot,
                        local_chunks,
                        local_marked,
                    );
                    let mut start = REF_ARRAY_CHUNK_LEN;
                    while start < len {
                        let end = (start + REF_ARRAY_CHUNK_LEN).min(len);
                        local_chunks.push(ChunkWork::RefArraySlice {
                            header,
                            start: u32::try_from(start).unwrap_or(u32::MAX),
                            end: u32::try_from(end).unwrap_or(u32::MAX),
                        });
                        start = end;
                    }
                }
            }
            FlatObjectKind::PrimitiveArray { .. } => {}
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot flat ReferenceArray range scanner"
    )]
    fn trace_ref_array_range(
        &self,
        header: *mut ObjectHeader,
        start: usize,
        end: usize,
        kind: CollectionKind,
        cycle_id: u64,
        worker_slot: Option<usize>,
        local_chunks: &mut Vec<ChunkWork>,
        local_marked: &mut usize,
    ) {
        let count = end.saturating_sub(start);
        if count == 0 {
            return;
        }
        // SAFETY: `start..end` lies within the live inline reference array payload.
        let base = unsafe {
            ObjectHeader::payload_ptr(header)
                .cast::<AtomicPtr<ObjectHeader>>()
                .add(start)
        };
        // SAFETY: `base..base+count` are aligned `AtomicPtr<ObjectHeader>` slots.
        unsafe {
            crate::simd::scan_ref_slots(base, count, |child| {
                self.mark_header_for_worker(
                    child,
                    kind,
                    cycle_id,
                    worker_slot,
                    local_chunks,
                    local_marked,
                );
            });
        }
    }

    pub(super) fn begin_mark_barrier(&self) -> Option<MarkBarrier<'_>> {
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return None;
        }
        self.active_mark_barriers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if state & MARK_BARRIERS_OPEN == 0
                    || (state & MARK_BARRIERS_COUNT_MASK) == MARK_BARRIERS_COUNT_MASK
                {
                    None
                } else {
                    Some(state + 1)
                }
            })
            .ok()
            .map(|_| MarkBarrier(&self.active_mark_barriers))
    }

    pub(super) fn begin_mark_barrier_or_sweep_state(&self) -> BarrierState<'_> {
        let mut state = self.active_mark_barriers.load(Ordering::Acquire);
        loop {
            if state & MARK_BARRIERS_OPEN != 0 {
                if (state & MARK_BARRIERS_COUNT_MASK) == MARK_BARRIERS_COUNT_MASK {
                    let cycle_id = self.active_cycle_id.load(Ordering::Acquire);
                    let kind = if self.active_kind.load(Ordering::Acquire) != 0 {
                        CollectionKind::Full
                    } else {
                        CollectionKind::Young
                    };
                    return BarrierState::Sweeping { cycle_id, kind };
                }
                match self.active_mark_barriers.compare_exchange_weak(
                    state,
                    state + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return BarrierState::Marking(MarkBarrier(&self.active_mark_barriers)),
                    Err(observed) => state = observed,
                }
            } else if state & MARK_BARRIERS_SWEEPING != 0 {
                let cycle_id = self.active_cycle_id.load(Ordering::Acquire);
                let kind = if self.active_kind.load(Ordering::Acquire) != 0 {
                    CollectionKind::Full
                } else {
                    CollectionKind::Young
                };
                // Confirm `MARK_BARRIERS_SWEEPING` still belongs to `cycle_id` so we never
                // pair a stale sweep flag from cycle N with `active_cycle_id = N + 1`.
                let after = self.active_mark_barriers.load(Ordering::Acquire);
                if (after & MARK_BARRIERS_SWEEPING) != 0
                    && self.active_cycle_id.load(Ordering::Acquire) == cycle_id
                {
                    return BarrierState::Sweeping { cycle_id, kind };
                }
                state = after;
            } else {
                return BarrierState::Idle;
            }
        }
    }

    /// Visits all off-heap references held by unloadable classes/loaders during a Young GC.
    pub(super) fn visit_class_unloading_young_roots(&self, out: &mut Vec<*mut ObjectHeader>) {
        let hooks: Vec<std::sync::Arc<dyn super::ClassUnloadingHook>> = self
            .class_unloading_hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for hook in hooks {
            hook.trace_all_for_young(&mut |hdr| {
                if !hdr.is_null() {
                    out.push(hdr);
                }
            });
        }
    }

    /// Iterates JLS §12.7 / JEP 371 conditional class/loader tracing hooks until a Full GC
    /// reachability fixpoint is reached (no newly marked loader/class reveals new heap edges).
    pub(super) fn drain_class_unloading_fixpoint(
        &self,
        kind: CollectionKind,
        cycle_id: u64,
        force_complete: bool,
    ) -> bool {
        if kind != CollectionKind::Full || !self.has_class_unloading_hooks.load(Ordering::Acquire) {
            return true;
        }
        let hooks: Vec<std::sync::Arc<dyn super::ClassUnloadingHook>> = self
            .class_unloading_hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if hooks.is_empty() {
            return true;
        }
        let mut discovered = Vec::new();
        loop {
            discovered.clear();
            let mut any_traced = false;
            let is_live = |hdr: *mut ObjectHeader| self.is_live_for_cycle(hdr, kind, cycle_id);
            for hook in &hooks {
                if hook.trace_marked_full(cycle_id, &is_live, &mut |hdr| {
                    if !hdr.is_null() {
                        discovered.push(hdr);
                    }
                }) {
                    any_traced = true;
                }
            }
            if !any_traced && discovered.is_empty() {
                return true;
            }
            for &hdr in &discovered {
                self.mark_header(hdr, kind, cycle_id);
            }
            if !self.drain_mark_queue(kind, cycle_id, force_complete) {
                return false;
            }
        }
    }

    pub(super) fn close_mark_barriers(&self, kind: CollectionKind, cycle_id: u64) -> bool {
        loop {
            if !self.drain_mark_queue(kind, cycle_id, true) {
                return false;
            }
            if !self.drain_class_unloading_fixpoint(kind, cycle_id, true) {
                return false;
            }
            // Atomically verify both lanes & all worker rings are empty while closing
            // mark-barrier admission and entering sweeping in a single CAS so recovery callers
            // observe zero gap between marking and sweeping.
            if self.work_pool.try_close_when_empty(
                &self.active_mark_barriers,
                MARK_BARRIERS_OPEN,
                MARK_BARRIERS_SWEEPING,
            ) {
                self.satb_active.store(0, Ordering::Release);
                return true;
            }
            #[cfg(not(target_family = "wasm"))]
            thread::yield_now();
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::too_many_lines,
    reason = "exercises LOS/external-LOS card scanning, chunk work, class-unloading hooks, and barrier states"
)]
mod tests {
    use super::*;
    use crate::cell::RwLock;
    use crate::{Configuration, Gc, Trace, TypeDescriptor};
    use std::sync::atomic::AtomicBool;

    struct LargeRustHolder {
        _pad: [u64; 2200],
        child: RwLock<Option<Gc<u64>>>,
    }

    // SAFETY: `LargeRustHolder` traces its only GC field `child`.
    unsafe impl Trace for LargeRustHolder {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }
    }

    #[repr(align(64))]
    struct ExtAlignedHolder {
        _pad: [u64; 8],
        child: RwLock<Option<Gc<u64>>>,
    }

    // SAFETY: `ExtAlignedHolder` traces its only GC field `child`.
    unsafe impl Trace for ExtAlignedHolder {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }
    }

    struct TestUnloadingHook {
        target: AtomicPtr<ObjectHeader>,
        fired: AtomicBool,
    }

    impl super::super::ClassUnloadingHook for TestUnloadingHook {
        fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
            let ptr = self.target.load(Ordering::Acquire);
            if !ptr.is_null() {
                visit(ptr);
            }
        }

        fn trace_marked_full(
            &self,
            _cycle_id: u64,
            _is_live: &dyn Fn(*mut ObjectHeader) -> bool,
            visit: &mut dyn FnMut(*mut ObjectHeader),
        ) -> bool {
            if !self.fired.swap(true, Ordering::AcqRel) {
                let ptr = self.target.load(Ordering::Acquire);
                if !ptr.is_null() {
                    visit(ptr);
                    return true;
                }
            }
            false
        }

        fn on_full_mark_complete(
            &self,
            _cycle_id: u64,
            _is_live: &dyn Fn(*mut ObjectHeader) -> bool,
        ) {
        }

        fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
    }

    #[test]
    fn marking_los_ext_los_dirty_cards_ref_slices_hooks_and_barrier_states() {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .incremental_step_size(16)
                .build(),
        );

        let rarr_tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::ReferenceArray,
            instance_size: 0,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 301,
            klass_owner: None,
        });
        let big_inst_size = crate::arena::MAX_IMMIX_OBJECT_SIZE + 128;
        let big_inst_tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: u32::try_from(big_inst_size).expect("u32"),
            ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32")]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 302,
            klass_owner: None,
        });

        // 1. Arena LOS ReferenceArray (> 16 KiB & > REF_ARRAY_SLICE_CHUNK), Arena LOS flat Instance,
        //    Arena LOS Rust object, and External LOS over-aligned Rust object.
        let los_elems = 3072u32;
        let (los_rarr, los_rarr_slot) = gc
            .alloc_flat_zeroed_rooted(
                HEADER_SIZE + (los_elems as usize) * 8,
                rarr_tid,
                los_elems,
                0,
            )
            .expect("los rarr");
        let (los_inst, los_inst_slot) = gc
            .alloc_flat_zeroed_rooted(big_inst_size, big_inst_tid, 0, 0)
            .expect("los inst");
        let rust_los = Gc::with_collector(
            &gc,
            LargeRustHolder {
                _pad: [0; 2200],
                child: RwLock::new(None),
            },
        );
        let ext_los = Gc::with_collector(
            &gc,
            ExtAlignedHolder {
                _pad: [0; 8],
                child: RwLock::new(None),
            },
        );

        // Promote all 4 LOS objects into OLD via Young GC cycles.
        for _ in 0..4 {
            gc.collect_young();
            while !gc.step() {}
        }

        // Allocate fresh YOUNG children and write them into all 4 OLD LOS containers with barriers.
        let (y1, y1_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 16, crate::header::TYPE_ID_BYTE_ARRAY, 16, 0)
            .expect("y1");
        let (y2, y2_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 16, crate::header::TYPE_ID_BYTE_ARRAY, 16, 0)
            .expect("y2");
        let y3 = Gc::with_collector(&gc, 33u64).into_rooted();
        let y4 = Gc::with_collector(&gc, 44u64).into_rooted();

        // SAFETY: `los_rarr` and `los_inst` are live rooted LOS headers.
        unsafe {
            let r_slot = ObjectHeader::payload_ptr(los_rarr).cast::<AtomicPtr<ObjectHeader>>();
            (&*r_slot).store(y1, Ordering::Release);
            gc.write_barrier_ref(
                HeapRef(los_rarr),
                (los_rarr as usize) + HEADER_SIZE,
                HeapRef::NULL,
            );

            let i_slot = los_inst
                .cast::<u8>()
                .add(HEADER_SIZE)
                .cast::<AtomicPtr<ObjectHeader>>();
            (&*i_slot).store(y2, Ordering::Release);
            gc.write_barrier_ref(
                HeapRef(los_inst),
                (los_inst as usize) + HEADER_SIZE,
                HeapRef::NULL,
            );
        }
        *rust_los.child.write() = Some(Gc::from_header_edge(
            std::sync::Arc::downgrade(&gc),
            y3.header_ptr(),
        ));
        rust_los.write_barrier(&gc);
        *ext_los.child.write() = Some(Gc::from_header_edge(
            std::sync::Arc::downgrade(&gc),
            y4.header_ptr(),
        ));
        ext_los.write_barrier(&gc);

        // Drop direct roots to y1..y4 so ONLY the OLD LOS dirty cards keep them alive during Young GC!
        gc.unroot_flat_header(y1_slot, y1);
        gc.unroot_flat_header(y2_slot, y2);
        drop(y3);
        drop(y4);

        // Register a ClassUnloadingHook pointing at a hidden target and exercise BOTH Young & Full GCs.
        let (hook_target, hook_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 16, crate::header::TYPE_ID_BYTE_ARRAY, 16, 0)
            .expect("hook target");
        let hook = std::sync::Arc::new(TestUnloadingHook {
            target: AtomicPtr::new(hook_target),
            fired: AtomicBool::new(false),
        });
        gc.register_class_unloading_hook(hook.clone());
        gc.unroot_flat_header(hook_slot, hook_target);

        // Young GC scans all 4 dirty LOS / External LOS cards and calls `visit_class_unloading_young_roots`.
        gc.collect_young();
        while !gc.step() {}
        assert_eq!(rust_los.child.read().as_deref().copied(), Some(33));
        assert_eq!(ext_los.child.read().as_deref().copied(), Some(44));

        // Incremental step while holding a write guard exercises `TraceProgress::Busy` deferral
        // without blocking; then release guard and run Full GC for `RefArraySlice` & fixpoint hook.
        {
            let _busy_guard = rust_los.child.write();
            gc.collect_young();
            let _ = gc.step();
        }
        gc.collect_full().expect("full gc");
        assert!(hook.fired.load(Ordering::Acquire));

        // Exercise `begin_mark_barrier_or_sweep_state` in Idle, Marking, and Sweeping states.
        assert!(matches!(
            gc.begin_mark_barrier_or_sweep_state(),
            BarrierState::Idle
        ));
        let prev = gc
            .active_mark_barriers
            .swap(MARK_BARRIERS_OPEN, Ordering::AcqRel);
        assert!(matches!(
            gc.begin_mark_barrier_or_sweep_state(),
            BarrierState::Marking(_)
        ));
        gc.active_mark_barriers
            .store(MARK_BARRIERS_SWEEPING, Ordering::Release);
        assert!(matches!(
            gc.begin_mark_barrier_or_sweep_state(),
            BarrierState::Sweeping { .. }
        ));
        gc.active_mark_barriers.store(prev, Ordering::Release);

        // Also directly exercise `scan_dirty_ext_los_into` for a flat External LOS object.
        let mut chunks = Vec::new();
        let mut marked = 0usize;
        gc.scan_dirty_ext_los_into(
            los_inst,
            gc.current_cycle_id(),
            None,
            &mut chunks,
            &mut marked,
        );

        drop(rust_los);
        drop(ext_los);
        gc.unroot_flat_header(los_inst_slot, los_inst);
        gc.unroot_flat_header(los_rarr_slot, los_rarr);
    }
}
