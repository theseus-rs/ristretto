use super::{CollectionKind, CycleStage, GarbageCollector, lock};
use crate::arena::{
    Arena, BLOCK_HEADER_SIZE, BLOCK_MASK, BLOCK_SIZE, BLOCK_STATE_ALLOCATING, BLOCK_STATE_FULL,
    BlockHeader, DropEntry, GEN_OLD, GEN_YOUNG, LINE_SHIFT, RECYCLE_LINE_LIMIT,
};
use crate::header::{ObjectHeader, rust_type_descriptor};
use crate::identity::ObjectId;
use std::sync::atomic::Ordering;

impl GarbageCollector {
    pub(super) fn execute_sweep_batch_parallel(
        &self,
        batch_blocks: Vec<*mut BlockHeader>,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut local_empty = Vec::new();
        let mut swept_objects = 0usize;
        let mut swept_bytes = 0usize;
        let mut promoted_objects = 0usize;

        for blk in batch_blocks {
            // SAFETY: `blk` was snapshotted from active arena blocks and has not been freed.
            let hdr = unsafe { &*blk };
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                continue;
            }
            let generation = hdr.generation.load(Ordering::Acquire);
            let has_young_allocs = hdr.has_young_allocs.load(Ordering::Acquire);
            if kind == CollectionKind::Young && generation == GEN_OLD && !has_young_allocs {
                continue;
            }

            // 1. Drop/finalize any dead `DropEntry` objects in this block (outside locks!).
            if hdr.has_drop_objects.load(Ordering::Acquire) {
                let dead = Self::extract_dead_drop_entries(hdr, kind, generation);
                for entry in dead {
                    self.destroy_dead_header(entry.header);
                }
            }

            // 2. O(1) exact accounting diff between pre-sweep allocation and marked survivors!
            let prev_objs = hdr.object_count.load(Ordering::Relaxed) as usize;
            let prev_bytes = hdr.charged_bytes.load(Ordering::Relaxed);

            let (dead_objs, dead_bytes, batch_promoted, is_empty) =
                if kind == CollectionKind::Young && generation == GEN_OLD {
                    self.sweep_mixed_old_block_young_cycle(blk, prev_objs, prev_bytes)
                } else {
                    self.sweep_block_full_or_young(
                        blk,
                        generation,
                        has_young_allocs,
                        prev_objs,
                        prev_bytes,
                    )
                };

            swept_objects = swept_objects.saturating_add(dead_objs);
            swept_bytes = swept_bytes.saturating_add(dead_bytes);
            promoted_objects = promoted_objects.saturating_add(batch_promoted);
            if is_empty {
                local_empty.push(blk);
            }
        }

        // Apply batch sweep stats immediately.
        if swept_objects > 0 {
            let _ = self
                .live_objects
                .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(swept_objects))
                });
        }
        if swept_bytes > 0 {
            self.release_managed_bytes(swept_bytes);
        }

        if swept_objects > 0 || swept_bytes > 0 || promoted_objects > 0 {
            let mut stats = lock(&self.stats);
            stats.objects_swept = stats.objects_swept.saturating_add(swept_objects);
            stats.bytes_freed = stats.bytes_freed.saturating_add(swept_bytes);
            stats.managed_bytes_freed = stats.managed_bytes_freed.saturating_add(swept_bytes);
            stats.objects_promoted = stats.objects_promoted.saturating_add(promoted_objects);
        }

        let should_finish = {
            let mut cycle = lock(&self.cycle);
            cycle.empty_blocks.extend(local_empty);
            cycle.cycle_freed_bytes = cycle.cycle_freed_bytes.saturating_add(swept_bytes);
            cycle.active_sweepers = cycle.active_sweepers.saturating_sub(1);
            if cycle.stage == CycleStage::Sweeping
                && cycle.sweep_cursor >= cycle.sweep_blocks.len()
                && cycle.active_sweepers == 0
            {
                cycle.stage = CycleStage::Finishing;
                true
            } else {
                false
            }
        };

        if should_finish {
            self.finish_sweep_and_close_cycle(kind, cycle_id);
        }
    }

    /// Sweeps young hole allocations inside a recycled `GEN_OLD` block during a minor cycle,
    /// leaving promoted `GEN_OLD` objects in `old_line_bitmap` completely untouched.
    fn sweep_mixed_old_block_young_cycle(
        &self,
        blk: *mut BlockHeader,
        prev_objs: usize,
        prev_bytes: usize,
    ) -> (usize, usize, usize, bool) {
        // SAFETY: `blk` is a valid Immix block exclusively owned by sweep.
        let hdr = unsafe { &*blk };
        let old_objs = hdr.old_object_count.load(Ordering::Relaxed) as usize;
        let old_bytes = hdr.old_charged_bytes.load(Ordering::Relaxed);
        let young_live_objs = hdr.cycle_live_objects.load(Ordering::Relaxed) as usize;
        let young_live_bytes = hdr.cycle_live_bytes.load(Ordering::Relaxed);

        let live_objs = old_objs.saturating_add(young_live_objs);
        let live_bytes = old_bytes.saturating_add(young_live_bytes);
        let dead_objs = prev_objs.saturating_sub(live_objs);
        let dead_bytes = prev_bytes.saturating_sub(live_bytes);

        hdr.object_count.store(
            u32::try_from(live_objs).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        hdr.charged_bytes.store(live_bytes, Ordering::Relaxed);
        hdr.sweep_cycle_id.store(0, Ordering::Release);

        if live_objs == 0 {
            return (dead_objs, dead_bytes, 0, true);
        }

        if young_live_objs == 0 {
            if dead_objs > 0 {
                let _ = self.sweep_mixed_old_block_objects(blk, false);
            }
            hdr.has_young_allocs.store(false, Ordering::Release);
            hdr.age.store(0, Ordering::Relaxed);
            let old_lines = hdr.load_old_lines();
            hdr.publish_lines_as_prev(old_lines);
            hdr.clear_mark_bitmap();
            let live_lines = BlockHeader::count_usable_lines(old_lines);
            if live_lines <= RECYCLE_LINE_LIMIT {
                self.arena.push_recyclable_old_block(blk);
            } else {
                hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
            }
            return (dead_objs, dead_bytes, 0, false);
        }

        let next_age = hdr.age.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let promote_young = usize::from(next_age) >= self.config.promotion_age;
        let promoted = if dead_objs > 0 || promote_young {
            self.sweep_mixed_old_block_objects(blk, promote_young)
        } else {
            0
        };
        let combined_lines = hdr.combine_old_and_curr_lines();
        let live_lines = BlockHeader::count_usable_lines(combined_lines);
        hdr.publish_lines_as_prev(combined_lines);
        if promote_young {
            hdr.old_object_count.store(
                u32::try_from(live_objs).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            hdr.old_charged_bytes.store(live_bytes, Ordering::Relaxed);
            hdr.store_old_lines(combined_lines);
            hdr.has_young_allocs.store(false, Ordering::Release);
            hdr.age.store(0, Ordering::Relaxed);
            hdr.clear_mark_bitmap();
            if live_lines <= RECYCLE_LINE_LIMIT {
                self.arena.push_recyclable_old_block(blk);
            } else {
                hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
            }
        } else if live_lines <= RECYCLE_LINE_LIMIT {
            self.arena.push_recyclable_block(blk);
        } else {
            hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
        }
        (dead_objs, dead_bytes, promoted, false)
    }

    /// Sweeps a `GEN_YOUNG` block (on any cycle) or a `GEN_OLD` block (on a Full cycle),
    /// recycling sparse blocks in both generations (`live_lines <= RECYCLE_LINE_LIMIT`).
    fn sweep_block_full_or_young(
        &self,
        blk: *mut BlockHeader,
        generation: u8,
        has_young_allocs: bool,
        prev_objs: usize,
        prev_bytes: usize,
    ) -> (usize, usize, usize, bool) {
        // SAFETY: `blk` is a valid Immix block exclusively owned by sweep.
        let hdr = unsafe { &*blk };
        let live_objs = hdr.cycle_live_objects.load(Ordering::Relaxed) as usize;
        let live_bytes = hdr.cycle_live_bytes.load(Ordering::Relaxed);
        let dead_objs = prev_objs.saturating_sub(live_objs);
        let dead_bytes = prev_bytes.saturating_sub(live_bytes);

        hdr.object_count.store(
            u32::try_from(live_objs).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        hdr.charged_bytes.store(live_bytes, Ordering::Relaxed);
        hdr.sweep_cycle_id.store(0, Ordering::Release);

        if live_objs == 0 {
            return (dead_objs, dead_bytes, 0, true);
        }

        let live_lines = hdr.count_live_lines();
        if generation == GEN_YOUNG {
            // Only promote young blocks to GEN_OLD when they are dense (>= 50% live lines)
            // OR 100% survived (`dead_objs == 0`, e.g. boot/static blocks). Sparse young
            // blocks with dead objects keep recycling their empty lines in GEN_YOUNG instead
            // of bloating OLD and forcing Full GCs!
            let next_age = hdr.age.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            let eligible_to_promote = dead_objs == 0 || live_lines >= 128;
            let promote = usize::from(next_age) >= self.config.promotion_age && eligible_to_promote;
            if !eligible_to_promote {
                hdr.age.store(0, Ordering::Relaxed);
            }
            let promoted = if promote || dead_objs > 0 {
                self.sweep_and_optionally_promote_block_objects(blk, promote)
            } else {
                0
            };
            hdr.publish_swept_lines();
            if promote {
                hdr.old_object_count.store(
                    u32::try_from(live_objs).unwrap_or(u32::MAX),
                    Ordering::Relaxed,
                );
                hdr.old_charged_bytes.store(live_bytes, Ordering::Relaxed);
                hdr.copy_curr_to_old_lines();
                hdr.has_young_allocs.store(false, Ordering::Release);
                hdr.age.store(0, Ordering::Relaxed);
                hdr.generation.store(GEN_OLD, Ordering::Release);
                hdr.clear_mark_bitmap();
                if live_lines <= RECYCLE_LINE_LIMIT {
                    self.arena.push_recyclable_old_block(blk);
                } else {
                    hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                }
            } else if live_lines <= RECYCLE_LINE_LIMIT {
                self.arena.push_recyclable_block(blk);
            } else {
                hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
            }
            return (dead_objs, dead_bytes, promoted, false);
        }

        // Full GC sweep of a `GEN_OLD` block (either pure old or mixed with young holes).
        let promoted = if dead_objs > 0 || has_young_allocs {
            self.sweep_and_optionally_promote_block_objects(blk, has_young_allocs)
        } else {
            0
        };
        hdr.old_object_count.store(
            u32::try_from(live_objs).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        hdr.old_charged_bytes.store(live_bytes, Ordering::Relaxed);
        hdr.copy_curr_to_old_lines();
        hdr.has_young_allocs.store(false, Ordering::Release);
        hdr.age.store(0, Ordering::Relaxed);
        hdr.publish_swept_lines();
        hdr.clear_mark_bitmap();
        if live_lines <= RECYCLE_LINE_LIMIT {
            self.arena.push_recyclable_old_block(blk);
        } else {
            hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
        }
        (dead_objs, dead_bytes, promoted, false)
    }

    fn extract_dead_drop_entries(
        blk: &BlockHeader,
        kind: CollectionKind,
        generation: u8,
    ) -> Vec<DropEntry> {
        let ptr = blk.drop_list.load(Ordering::Acquire);
        if ptr.is_null() {
            return Vec::new();
        }
        // SAFETY: `ptr` lives until arena teardown.
        let list = unsafe { &*ptr };
        let mut entries = lock(&list.entries);
        let mut dead = Vec::new();
        let mut idx = 0;
        let preserve_old_lines = kind == CollectionKind::Young && generation == GEN_OLD;
        while idx < entries.len() {
            let Some(&entry) = entries.get(idx) else {
                break;
            };
            let offset = (entry.header as usize) & BLOCK_MASK;
            let keep_old = preserve_old_lines && blk.is_old_line(offset >> LINE_SHIFT);
            if keep_old || blk.is_granule_marked(offset) {
                idx += 1;
            } else {
                let removed = entries.swap_remove(idx);
                blk.clear_object_start(offset);
                dead.push(removed);
            }
        }
        if entries.is_empty() {
            blk.has_drop_objects.store(false, Ordering::Release);
        }
        dead
    }

    /// O(1) word-wise bitmap sweep: clears all dead bits in `obj_start_bitmap` in 64 plain stores
    /// (`starts & marks`, zero per-object atomic RMWs!), optionally promoting unmarked-old survivors.
    /// Returns the number of objects newly transitioned from young to old.
    fn sweep_and_optionally_promote_block_objects(
        &self,
        blk: *mut BlockHeader,
        promote: bool,
    ) -> usize {
        // SAFETY: `blk` is a valid Immix block exclusively owned by sweep.
        let hdr = unsafe { &*blk };
        let base = blk.cast::<u8>();
        let mut newly_promoted = 0usize;
        for (word_idx, (start_word, mark_word)) in hdr
            .obj_start_bitmap
            .iter()
            .zip(hdr.mark_bitmap.iter())
            .enumerate()
        {
            let starts = start_word.load(Ordering::Acquire);
            if starts == 0 {
                continue;
            }
            let marks = mark_word.load(Ordering::Acquire);
            let live = starts & marks;
            if live != starts {
                start_word.store(live, Ordering::Release);
            }
            if promote {
                let mut mask = live;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    if (BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                        // SAFETY: `offset` came from `obj_start_bitmap` inside `blk`.
                        unsafe {
                            let obj_hdr = base.add(offset).cast::<ObjectHeader>();
                            if !(&*obj_hdr).is_old() {
                                (&*obj_hdr).set_old();
                                self.arena.mark_card_for_addr(obj_hdr, 0);
                                newly_promoted += 1;
                            }
                        }
                    }
                }
            }
        }
        newly_promoted
    }

    /// Word-wise mixed-generation bitmap sweep for a recycled `GEN_OLD` block during a minor cycle:
    /// preserves all `obj_start_bitmap` bits in `old_line_bitmap`, sweeps dead bits in young hole
    /// lines (`!old_mask`), and optionally promotes surviving young objects in place.
    fn sweep_mixed_old_block_objects(&self, blk: *mut BlockHeader, promote_young: bool) -> usize {
        // SAFETY: `blk` is a valid Immix block exclusively owned by sweep.
        let hdr = unsafe { &*blk };
        let base = blk.cast::<u8>();
        let mut newly_promoted = 0usize;
        for (word_idx, (start_word, mark_word)) in hdr
            .obj_start_bitmap
            .iter()
            .zip(hdr.mark_bitmap.iter())
            .enumerate()
        {
            let starts = start_word.load(Ordering::Acquire);
            if starts == 0 {
                continue;
            }
            let old_mask = hdr.old_granule_mask(word_idx);
            let marks = mark_word.load(Ordering::Acquire);
            let live_old = starts & old_mask;
            let live_young = (starts & !old_mask) & marks;
            let live = live_old | live_young;
            if live != starts {
                start_word.store(live, Ordering::Release);
            }
            if promote_young {
                let mut mask = live_young;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    if (BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                        // SAFETY: `offset` came from `obj_start_bitmap` inside `blk`.
                        unsafe {
                            let obj_hdr = base.add(offset).cast::<ObjectHeader>();
                            if !(&*obj_hdr).is_old() {
                                (&*obj_hdr).set_old();
                                self.arena.mark_card_for_addr(obj_hdr, 0);
                                newly_promoted += 1;
                            }
                        }
                    }
                }
            }
        }
        newly_promoted
    }

    #[expect(
        clippy::too_many_lines,
        reason = "sweep finalization across Immix, LOS, and stats"
    )]
    pub(super) fn finish_sweep_and_close_cycle(&self, kind: CollectionKind, cur_cycle: u32) {
        // 1. Reclaim empty Immix blocks back to arena in O(1).
        let empty = {
            let mut cycle = lock(&self.cycle);
            std::mem::take(&mut cycle.empty_blocks)
        };
        let decommit = kind == CollectionKind::Full && empty.len() > 32;
        self.arena.reclaim_empty_blocks(&empty, decommit);

        // 2. Single-pass O(N) Arena LOS sweep (Native Unix), honoring G1-TAMS (`born_cycle_id < cur_cycle`).
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        let (mut los_swept_objs, mut los_swept_bytes, mut los_promoted) = {
            let (swept_o, swept_b, prom, deferred) = self.arena.sweep_arena_los_spans(
                kind == CollectionKind::Full,
                cur_cycle,
                self.config.promotion_age,
                &self.types,
            );
            if !deferred.is_empty() {
                for &(_, obj_hdr) in &deferred {
                    self.destroy_dead_header(obj_hdr);
                }
                self.arena
                    .reclaim_deferred_los_spans(&deferred, kind == CollectionKind::Full);
            }
            (swept_o, swept_b, prom)
        };
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        let (mut los_swept_objs, mut los_swept_bytes, mut los_promoted) = (0usize, 0usize, 0usize);

        // 3. Sweep External LOS entries, honoring G1-TAMS (`born_cycle_id < cur_cycle`).
        let dead_external = {
            let mut los = lock(&self.arena.external_los);
            let mut dead = Vec::new();
            let mut idx = 0;
            while idx < los.len() {
                let Some(entry) = los.get_mut(idx) else {
                    break;
                };
                if entry.born_cycle_id >= cur_cycle
                    || (kind == CollectionKind::Young && entry.generation == GEN_OLD)
                {
                    idx += 1;
                    continue;
                }
                let marked = entry.marked_cycle_id.load(Ordering::Acquire) == cur_cycle;
                if marked {
                    if entry.generation == GEN_YOUNG {
                        entry.age = entry.age.saturating_add(1);
                        if usize::from(entry.age) >= self.config.promotion_age {
                            // SAFETY: `entry.header` is live.
                            unsafe {
                                (&*entry.header).set_old();
                            }
                            entry.dirty_card.store(true, Ordering::Release);
                            entry.generation = GEN_OLD;
                            los_promoted += 1;
                        }
                    }
                    idx += 1;
                } else {
                    let removed = los.swap_remove(idx);
                    los_swept_objs += 1;
                    los_swept_bytes = los_swept_bytes.saturating_add(removed.charged_bytes);
                    dead.push(removed);
                }
            }
            dead
        };
        for entry in dead_external {
            self.destroy_dead_header(entry.header);
            // SAFETY: value dropped above; no live references remain.
            unsafe {
                Arena::dealloc_external_los(&entry);
            }
        }

        if los_swept_objs > 0 {
            let _ = self
                .live_objects
                .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(los_swept_objs))
                });
        }
        if los_swept_bytes > 0 {
            self.release_managed_bytes(los_swept_bytes);
        }

        // 4. Refresh `target_old` on active weak slots so minor collections skip promoted targets!
        {
            let _ref_guard = lock(&self.reference_lock);
            let slots = lock(&self.weak_slots);
            for weak in slots.iter() {
                if let Some(slot) = weak.upgrade()
                    && !slot.cleared.load(Ordering::Acquire)
                    && !slot.target_old.load(Ordering::Acquire)
                {
                    let target = slot.target.load(Ordering::Acquire);
                    if !target.is_null() {
                        // SAFETY: non-cleared weak slot points to a live header.
                        if unsafe { (&*target).is_old() } {
                            slot.target_old.store(true, Ordering::Release);
                        }
                    }
                }
            }
        }

        // 5. Close cycle and update statistics & adaptive pacing.
        self.diagnostics
            .pending_barrier_records
            .store(0, Ordering::Relaxed);
        self.tams_cycle_id.store(0, Ordering::Release);
        let post_live = self.managed_bytes.load(Ordering::Relaxed);
        let post_committed_bytes = self.arena.committed_blocks().saturating_mul(BLOCK_SIZE);
        let limit = self.config.max_heap_bytes;
        let duration = {
            let mut cycle = lock(&self.cycle);
            cycle.stage = CycleStage::Idle;
            self.active_mark_barriers.store(0, Ordering::Release);
            self.cycle_active.store(false, Ordering::Release);
            cycle.total_generation += 1;
            match kind {
                CollectionKind::Full => {
                    cycle.full_generation += 1;
                    cycle.young_since_full = 0;
                }
                CollectionKind::Young => {
                    cycle.young_since_full += 1;
                    if (self.config.full_collection_interval > 0
                        && cycle.young_since_full >= self.config.full_collection_interval)
                        || (self.config.allocation_threshold != usize::MAX
                            && limit != usize::MAX
                            && (post_live > (limit * 55) / 100
                                || (limit >= BLOCK_SIZE * 4
                                    && post_committed_bytes >= (limit * 70) / 100)))
                    {
                        cycle.pending_full = true;
                    }
                }
            }
            let started_at = cycle.started_at;
            let used_before = cycle.used_before;
            let committed_before = cycle.committed_before;
            let elapsed = started_at.map(|s| s.elapsed());
            self.cycle_cv.notify_all();
            (started_at, used_before, committed_before, elapsed)
        };
        let (cycle_started_at, used_before, committed_before, duration) = duration;
        let ended_at = crate::diagnostics::now();

        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        if let Some(recorder) = &self.pause_recorder {
            recorder.collection_completed();
        }
        let used_after = self.managed_bytes.load(Ordering::Relaxed);
        let committed_after = self.committed_heap_bytes();
        let mut stats = lock(&self.stats);
        stats.collections_completed = stats.collections_completed.saturating_add(1);
        match kind {
            CollectionKind::Young => {
                stats.young_collections = stats.young_collections.saturating_add(1);
            }
            CollectionKind::Full => {
                stats.full_collections = stats.full_collections.saturating_add(1);
                if ended_at.is_some() {
                    stats.last_full_collection_end = ended_at;
                }
            }
        }
        stats.objects_swept = stats.objects_swept.saturating_add(los_swept_objs);
        stats.bytes_freed = stats.bytes_freed.saturating_add(los_swept_bytes);
        stats.managed_bytes_freed = stats.managed_bytes_freed.saturating_add(los_swept_bytes);
        stats.objects_promoted = stats.objects_promoted.saturating_add(los_promoted);
        stats.live_objects = self.live_objects.load(Ordering::Relaxed);
        stats.bytes_managed = used_after;
        stats.bytes_live = used_after;
        let gc_id = stats.collections_completed as u64;
        stats.last_gc_info = Some(crate::config::GcRecord {
            id: gc_id,
            is_full: kind == CollectionKind::Full,
            started_at: cycle_started_at,
            ended_at,
            used_before,
            committed_before,
            used_after,
            committed_after,
            max_bytes: self.config.max_heap_bytes,
        });
        if let Some(d) = duration {
            stats.last_collection_duration = Some(d);
            stats.total_collection_time = stats.total_collection_time.saturating_add(d);
            let us = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
            stats.concurrent_time_us = stats.concurrent_time_us.saturating_add(us);
        }
        drop(stats);
        {
            let mut pacing = lock(&self.pacing);
            pacing.samples = pacing.samples.saturating_add(1);
            if let Some(d) = duration {
                let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                if ns > 0 {
                    pacing.reclaim_latency_ns = ns;
                }
            }
        }
    }

    /// Runs finalizer, drops Rust payload, and removes any cold `handle_index` entry for a dead header.
    pub(super) fn destroy_dead_header(&self, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        // SAFETY: `header` is unreachable and exclusively owned by sweep.
        let hdr = unsafe { &*header };
        if hdr.has_handle_registration()
            && let Some(raw_id) = hdr.existing_id()
        {
            let id = ObjectId::from_i64(raw_id.cast_signed());
            self.handle_index
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            if self.has_handle_reclaim_hooks.load(Ordering::Acquire) {
                let handle_id = id.to_i64();
                let hooks = self
                    .handle_reclaim_hooks
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for hook in hooks.iter() {
                    hook(handle_id);
                }
            }
        }
        if !hdr.has_drop() || !hdr.is_rust_gc() {
            return;
        }
        let Some(desc) = rust_type_descriptor(hdr.type_id) else {
            return;
        };
        let payload = ObjectHeader::payload_ptr(header);
        if let Some(finalize_fn) = desc.finalize_fn {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `payload` is a live initialized `T` whose finalizer hasn't run.
                unsafe {
                    finalize_fn(payload.cast());
                }
            }));
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `payload` is initialized and being dropped exactly once during sweep.
            unsafe {
                (desc.drop_fn)(payload);
            }
        }));
    }
}
