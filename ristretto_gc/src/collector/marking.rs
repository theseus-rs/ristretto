use super::{
    BarrierState, CollectionKind, CycleStage, GarbageCollector, MARK_BARRIERS_COUNT_MASK,
    MARK_BARRIERS_OPEN, MARK_BARRIERS_SWEEPING, MarkBarrier, MarkWork, OldCardSource,
    TraceProgress, lock,
};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use crate::arena::{BLOCK_HEADER_SIZE, CARD_SIZE};
use crate::arena::{BLOCK_MASK, BlockHeader, GEN_OLD};
#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use crate::header::HeapRef;
use crate::header::{FlatObjectKind, HEADER_SIZE, ObjectHeader, rust_type_descriptor};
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
}

impl GarbageCollector {
    pub(super) fn execute_root_scan(&self, kind: CollectionKind, cycle_id: u32) {
        {
            let cycle = lock(&self.cycle);
            if cycle.stage != CycleStage::RootScan {
                return;
            }
        }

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

        // 2. Scan all 16 sharded GlobalRoots (owning Gc<T>, Java statics, class mirrors, pending refs).
        self.global_roots.visit_all(|hdr| {
            discovered_roots.push(hdr);
        });

        // 3. Mark all discovered roots into a local mark buffer and flush once.
        let mut local_stack = Vec::with_capacity(256);
        let mut local_marked = 0usize;
        for hdr in discovered_roots {
            self.mark_header_into(hdr, kind, cycle_id, &mut local_stack, &mut local_marked);
        }

        // 4. For Young collections, scan dirty cards in OLD blocks and OLD external LOS!
        if kind == CollectionKind::Young {
            self.scan_old_dirty_cards(cycle_id);
        }

        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            let mut queue = lock(&self.mark_queue);
            queue.extend(local_stack.into_iter().map(MarkWork::plain));
        }

        let mut cycle = lock(&self.cycle);
        if cycle.stage == CycleStage::RootScan {
            cycle.stage = CycleStage::Marking;
            self.cycle_cv.notify_all();
        }
    }

    fn scan_old_dirty_cards(&self, cycle_id: u32) {
        let mut deferred_old_work: Vec<MarkWork> = Vec::new();

        // Scan Immix OLD blocks' dirty cards.
        let blocks = self.arena.snapshot_active_blocks();
        for blk in blocks {
            // SAFETY: `blk` is a live block in the arena.
            let hdr = unsafe { &*blk };
            if hdr.generation.load(Ordering::Acquire) != GEN_OLD {
                continue;
            }
            // SAFETY: `blk` is a live OLD Immix block belonging to this arena.
            unsafe {
                self.arena.scan_and_clear_dirty_cards(blk, 1, |card_idx| {
                    let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                    BlockHeader::visit_objects_in_card(blk, card_idx, |obj_hdr| {
                        // SAFETY: `obj_hdr` came from `obj_start_bitmap` inside live OLD `blk`.
                        let obj = &*obj_hdr;
                        // Skip young objects allocated into recycled holes of a `GEN_OLD` block:
                        // remembered-set scanning only traces old-to-young edges from old objects.
                        if !obj.is_old() {
                            return;
                        }
                        if obj.is_rust_gc() {
                            if rust_type_descriptor(obj.type_id)
                                .is_some_and(|desc| desc.may_contain_refs)
                            {
                                deferred_old_work.push(MarkWork {
                                    header: obj_hdr,
                                    offset: 0,
                                    old_source: OldCardSource::ImmixCard {
                                        block: blk,
                                        card_idx,
                                    },
                                    saw_young: false,
                                });
                            }
                        } else {
                            self.trace_object_for_cycle(obj_hdr, CollectionKind::Young, cycle_id);
                        }
                    });
                    CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true)
                });
            }
        }

        // Scan OLD Arena LOS spans' dirty cards (Native Unix).
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let spans = self.arena.snapshot_arena_los_spans();
            for (span, obj_hdr) in spans {
                // SAFETY: `obj_hdr` sits at `BLOCK_HEADER_SIZE` inside `span.start_block`.
                let blk = unsafe { BlockHeader::from_interior_ptr(obj_hdr.cast::<u8>()) };
                // SAFETY: `blk` is the head block of `span`.
                if unsafe { (&*blk).generation.load(Ordering::Acquire) } != GEN_OLD {
                    continue;
                }
                // SAFETY: `blk` is the live head block of `span`.
                unsafe {
                    self.arena
                        .scan_and_clear_dirty_cards(blk, span.span_blocks, |card_idx| {
                            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                            self.trace_los_card_for_young(obj_hdr, card_idx, cycle_id);
                            CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true)
                        });
                }
            }
        }

        // Scan OLD External LOS entries with dirty cards.
        let dirty_external: Vec<*mut ObjectHeader> = {
            let los = lock(&self.arena.external_los);
            los.iter()
                .filter_map(|entry| {
                    (entry.generation == GEN_OLD && entry.dirty_card.swap(false, Ordering::AcqRel))
                        .then_some(entry.header)
                })
                .collect()
        };
        if !dirty_external.is_empty() {
            // Pair with `mark_external_los_card`'s SeqCst fence to prevent Store-Load reordering
            // between clearing `dirty_card` and scanning fields of `dirty_external`.
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        for obj_hdr in dirty_external {
            // SAFETY: `obj_hdr` is a live OLD external LOS header.
            let obj = unsafe { &*obj_hdr };
            if obj.is_rust_gc() {
                if rust_type_descriptor(obj.type_id).is_some_and(|desc| desc.may_contain_refs) {
                    deferred_old_work.push(MarkWork {
                        header: obj_hdr,
                        offset: 0,
                        old_source: OldCardSource::ExternalLos(obj_hdr),
                        saw_young: false,
                    });
                }
            } else {
                let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                self.trace_object_for_cycle(obj_hdr, CollectionKind::Young, cycle_id);
                if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true) {
                    self.arena.mark_external_los_card(obj_hdr);
                }
            }
        }

        if !deferred_old_work.is_empty() {
            lock(&self.mark_queue).extend(deferred_old_work);
        }
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    fn trace_los_card_for_young(&self, obj_hdr: *mut ObjectHeader, card_idx: usize, cycle_id: u32) {
        // SAFETY: `obj_hdr` is a valid live LOS object header.
        let hdr = unsafe { &*obj_hdr };
        if !hdr.is_rust_gc()
            && let Some(desc) = self.types.get(hdr.type_id)
            && matches!(desc.kind, FlatObjectKind::ReferenceArray)
        {
            // Fast lock-free slice-only card scan for huge flat reference arrays (e.g., Object[4097]!).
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
            let payload = ObjectHeader::payload_ptr(obj_hdr).cast::<AtomicPtr<ObjectHeader>>();
            for idx in start_elem..end_elem {
                // SAFETY: `idx < len` within the live reference array.
                let child = unsafe { (&*payload.add(idx)).load(Ordering::Acquire) };
                if !child.is_null() {
                    self.mark_header(child, CollectionKind::Young, cycle_id);
                }
            }
            return;
        }
        self.trace_object_for_cycle(obj_hdr, CollectionKind::Young, cycle_id);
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
                    self.arena.mark_card_index_dirty(block, card_idx);
                }
            }
            OldCardSource::ExternalLos(header) => {
                self.arena.mark_external_los_card(header);
            }
        }
    }

    fn trace_work_step(
        &self,
        work: &mut MarkWork,
        budget: usize,
        kind: CollectionKind,
        cycle_id: u32,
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

    pub(super) fn execute_mark_batch_parallel(
        &self,
        mut local_stack: Vec<MarkWork>,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut remaining = self.config.incremental_step_size.max(8);
        let mut deferred = Vec::new();
        let mut children = Vec::new();
        let mut local_marked = 0usize;
        while remaining > 0 {
            let Some(mut item) = local_stack.pop() else {
                break;
            };
            let prev_offset = item.offset;
            // SAFETY: mark work retains a live header until the cycle finishes.
            let progress = if unsafe { (&*item.header).is_rust_gc() } {
                self.trace_work_step(&mut item, remaining, kind, cycle_id)
            } else {
                self.trace_object_for_cycle_into(
                    item.header,
                    kind,
                    cycle_id,
                    &mut children,
                    &mut local_marked,
                );
                local_stack.extend(children.drain(..).map(MarkWork::plain));
                TraceProgress::Complete
            };
            match progress {
                TraceProgress::Complete => {
                    self.retain_old_card_if_needed(&item);
                    remaining = remaining.saturating_sub(1);
                }
                TraceProgress::Continue(offset) => {
                    let consumed = offset.saturating_sub(prev_offset).max(1);
                    item.offset = offset;
                    local_stack.push(item);
                    remaining = remaining.saturating_sub(consumed);
                }
                TraceProgress::Busy => {
                    deferred.push(item);
                    remaining = remaining.saturating_sub(1);
                }
            }
        }
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() || !deferred.is_empty() {
            let mut queue = lock(&self.mark_queue);
            queue.splice(0..0, deferred);
            queue.extend(local_stack);
        }
        let mut cycle = lock(&self.cycle);
        cycle.active_markers = cycle.active_markers.saturating_sub(1);
        if cycle.stage == CycleStage::Marking
            && cycle.active_markers == 0
            && lock(&self.mark_queue).is_empty()
        {
            cycle.stage = CycleStage::Remark;
            self.cycle_cv.notify_all();
        }
    }

    pub(super) fn execute_remark(&self, kind: CollectionKind, cycle_id: u32) {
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
        // Also re-scan global roots created concurrently during marking.
        self.global_roots.visit_all(|hdr| {
            satb_roots.push(hdr);
        });
        let mut local_stack = Vec::with_capacity(satb_roots.len().max(64));
        let mut local_marked = 0usize;
        for hdr in satb_roots {
            self.mark_header_into(hdr, kind, cycle_id, &mut local_stack, &mut local_marked);
        }
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            lock(&self.mark_queue).extend(local_stack.into_iter().map(MarkWork::plain));
        }
        // For Young collections, re-scan any old cards dirtied concurrently during marking.
        if kind == CollectionKind::Young {
            self.scan_old_dirty_cards(cycle_id);
        }
        // Drain transitive closure from remark roots without deadlocking on busy locks.
        if !self.drain_mark_queue(kind, cycle_id, false) {
            return;
        }

        let mut cycle = lock(&self.cycle);
        if cycle.stage == CycleStage::Remark {
            cycle.stage = CycleStage::RefProcess;
        }
    }

    pub(super) fn drain_mark_queue(
        &self,
        kind: CollectionKind,
        cycle_id: u32,
        force_complete: bool,
    ) -> bool {
        let step_budget = self.config.incremental_step_size.max(64);
        loop {
            let batch: Vec<MarkWork> = {
                let mut queue = lock(&self.mark_queue);
                if queue.is_empty() {
                    return true;
                }
                std::mem::take(&mut *queue)
            };
            let mut deferred: Vec<MarkWork> = Vec::new();
            let mut progressed = false;
            for mut item in batch {
                match self.trace_work_step(&mut item, step_budget, kind, cycle_id) {
                    TraceProgress::Complete => {
                        self.retain_old_card_if_needed(&item);
                        progressed = true;
                    }
                    TraceProgress::Continue(next_offset) => {
                        item.offset = next_offset;
                        deferred.push(item);
                        progressed = true;
                    }
                    TraceProgress::Busy => {
                        if force_complete && !crate::cell::has_guards() {
                            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                            self.trace_object_for_cycle(item.header, kind, cycle_id);
                            if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(false) {
                                item.saw_young = true;
                            }
                            self.retain_old_card_if_needed(&item);
                            progressed = true;
                        } else {
                            deferred.push(item);
                        }
                    }
                }
            }
            if !deferred.is_empty() {
                let mut queue = lock(&self.mark_queue);
                queue.splice(0..0, deferred);
                if !progressed {
                    return false;
                }
            }
        }
    }

    /// Returns true if a non-external-LOS `hdr` is live for `cycle_id` (marked, old during Young,
    /// or G1-TAMS newborn).
    pub(super) fn is_live_for_cycle_non_external(
        hdr: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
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
        cycle_id: u32,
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

    pub(super) fn mark_header(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut local_stack = Vec::new();
        let mut local_marked = 0usize;
        self.mark_header_into(header, kind, cycle_id, &mut local_stack, &mut local_marked);
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            lock(&self.mark_queue).extend(local_stack.into_iter().map(MarkWork::plain));
        }
    }

    /// Marks a single header for `cycle_id`, returning `true` iff it was newly marked and may
    /// contain outgoing references that must be traced.
    #[inline]
    fn mark_header_one(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
        local_marked: &mut usize,
    ) -> bool {
        if header.is_null() {
            return false;
        }
        // SAFETY: `header` is a reachable managed object pointer.
        let hdr = unsafe { &*header };
        if kind == CollectionKind::Young {
            if hdr.is_old() {
                return false;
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
                return false;
            }
            let offset = (header as usize) & BLOCK_MASK;
            if !blk_ref.try_mark_granule(offset) {
                return false;
            }
            Some((blk, offset))
        } else if hdr.is_external_los() {
            if !self.arena.try_mark_external_los(header, cycle_id) {
                return false;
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
                return false;
            }
            if blk_ref.los_marked_cycle_id.swap(cycle_id, Ordering::AcqRel) == cycle_id {
                return false;
            }
            None
        };

        *local_marked += 1;

        // Compute object size & charged bytes + whether it may have outgoing edges (100% lock-free!).
        let (total_size, charged_bytes, may_have_refs) = if hdr.is_rust_gc() {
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
        } else if let Some(desc) = self.types.get(hdr.type_id) {
            let sz = desc.total_alloc_size(hdr.aux);
            let refs = match desc.kind {
                FlatObjectKind::Instance => !desc.ref_offsets.is_empty(),
                FlatObjectKind::ReferenceArray => hdr.aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (sz, sz, refs)
        } else {
            (HEADER_SIZE, HEADER_SIZE, false)
        };

        // Update Immix block line marks, `obj_start_bitmap`, and exact cycle live tallies ONLY
        // for blocks participating in `cycle_id`'s sweep (not currently-ALLOCATING blocks!).
        if let Some((blk, offset)) = immix_blk_and_off {
            // SAFETY: `blk` is valid while `header` is reachable.
            let blk_ref = unsafe { &*blk };
            if blk_ref.sweep_cycle_id.load(Ordering::Acquire) == cycle_id {
                blk_ref.mark_lines(offset, total_size);
                blk_ref.set_object_start(offset);
                blk_ref.record_marked_object(charged_bytes);
            }
        }

        may_have_refs
    }

    #[inline]
    fn mark_header_into(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
        local_stack: &mut Vec<*mut ObjectHeader>,
        local_marked: &mut usize,
    ) {
        if self.mark_header_one(header, kind, cycle_id, local_marked) {
            local_stack.push(header);
        }
    }

    fn trace_object_for_cycle(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut local_stack = Vec::new();
        let mut local_marked = 0;
        self.trace_object_for_cycle_into(
            header,
            kind,
            cycle_id,
            &mut local_stack,
            &mut local_marked,
        );
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            lock(&self.mark_queue).extend(local_stack.into_iter().map(MarkWork::plain));
        }
    }

    #[inline]
    fn trace_object_for_cycle_into(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
        local_stack: &mut Vec<*mut ObjectHeader>,
        local_marked: &mut usize,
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

        // Lock-free, zero-allocation flat JVM instance/array tracing (zero enum dispatch!).
        let Some(desc) = self.types.get(hdr.type_id) else {
            return;
        };
        match desc.kind {
            FlatObjectKind::Instance => {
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
                        self.mark_header_into(child, kind, cycle_id, local_stack, local_marked);
                    }
                }
            }
            FlatObjectKind::ReferenceArray => {
                let len = hdr.aux as usize;
                let base = ObjectHeader::payload_ptr(header).cast::<AtomicPtr<ObjectHeader>>();
                let mut idx = 0usize;
                while idx + 4 <= len {
                    // SAFETY: `idx + 4 <= len` within the inline reference array.
                    let (c0, c1, c2, c3) = unsafe {
                        (
                            (&*base.add(idx)).load(Ordering::Relaxed),
                            (&*base.add(idx + 1)).load(Ordering::Relaxed),
                            (&*base.add(idx + 2)).load(Ordering::Relaxed),
                            (&*base.add(idx + 3)).load(Ordering::Relaxed),
                        )
                    };
                    if ((c0 as usize) | (c1 as usize) | (c2 as usize) | (c3 as usize)) != 0 {
                        std::sync::atomic::fence(Ordering::Acquire);
                        for child in [c0, c1, c2, c3] {
                            if !child.is_null() {
                                self.mark_header_into(
                                    child,
                                    kind,
                                    cycle_id,
                                    local_stack,
                                    local_marked,
                                );
                            }
                        }
                    }
                    idx += 4;
                }
                while idx < len {
                    // SAFETY: `idx < len` within the inline reference array.
                    let child = unsafe { (&*base.add(idx)).load(Ordering::Acquire) };
                    if !child.is_null() {
                        self.mark_header_into(child, kind, cycle_id, local_stack, local_marked);
                    }
                    idx += 1;
                }
            }
            FlatObjectKind::PrimitiveArray { .. } => {}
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
                    return BarrierState::Sweeping;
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
                return BarrierState::Sweeping;
            } else {
                return BarrierState::Idle;
            }
        }
    }

    pub(super) fn close_mark_barriers(&self, kind: CollectionKind, cycle_id: u32) -> bool {
        loop {
            if !self.drain_mark_queue(kind, cycle_id, true) {
                return false;
            }
            let queue = lock(&self.mark_queue);
            // Atomically close mark-barrier admission and enter sweeping in a single CAS
            // on the same word so recovery callers observe zero gap between marking and sweeping.
            if queue.is_empty()
                && self
                    .active_mark_barriers
                    .compare_exchange(
                        MARK_BARRIERS_OPEN,
                        MARK_BARRIERS_SWEEPING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
            {
                self.satb_active.store(0, Ordering::Release);
                return true;
            }
            drop(queue);
            #[cfg(not(target_family = "wasm"))]
            thread::yield_now();
        }
    }
}
