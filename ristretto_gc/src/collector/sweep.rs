use super::{CollectionKind, CycleStage, GarbageCollector, lock};
use crate::arena::{
    Arena, BLOCK_HEADER_SIZE, BLOCK_MASK, BLOCK_SIZE, BLOCK_STATE_ALLOCATING, BLOCK_STATE_FULL,
    BlockHeader, CARD_DIRTY, DropEntry, FIRST_USABLE_LINE, GEN_MIXED, GEN_OLD, GEN_YOUNG,
    MIN_PREFERRED_HOLE_BYTES, OLD_RECYCLE_LINE_LIMIT, RECYCLE_LINE_LIMIT,
};
use crate::header::{HEADER_SIZE, ObjectHeader, rust_type_descriptor};
use crate::identity::ObjectId;
use std::sync::atomic::Ordering;

impl GarbageCollector {
    #[expect(
        clippy::too_many_lines,
        reason = "parallel Immix block sweep, promotion, stats, and phase transition"
    )]
    pub(super) fn execute_sweep_batch_parallel(
        &self,
        batch_blocks: Vec<*mut BlockHeader>,
        kind: CollectionKind,
        cycle_id: u64,
    ) {
        let mut local_empty = Vec::new();
        let mut local_recyclable = Vec::new();
        let mut local_old_recyclable = Vec::new();
        let mut swept_objects = 0usize;
        let mut swept_bytes = 0usize;
        let mut promoted_objects = 0usize;
        let mut promoted_bytes = 0usize;
        let mut old_prev_bytes = 0usize;
        let mut old_dead_bytes = 0usize;
        let mut old_live_bytes = 0usize;
        let promotion_age = self.effective_promotion_age();

        for blk in batch_blocks {
            // SAFETY: `blk` was snapshotted from active arena blocks and has not been freed.
            let hdr = unsafe { &*blk };
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                continue;
            }
            let generation = hdr.generation.load(Ordering::Acquire);
            if kind == CollectionKind::Young && generation == GEN_OLD {
                continue;
            }

            if kind == CollectionKind::Young && generation == GEN_MIXED {
                // Line-segregated Young sweep of a `GEN_MIXED` block: old objects pinned in
                // `old_line_bitmap` stay untouched while dead young objects in free holes are
                // swept, accounted, and recycled back to TLABs.
                let old_objs = hdr.old_live_objects.load(Ordering::Relaxed) as usize;
                let old_bytes = hdr.old_charged_bytes.load(Ordering::Relaxed);
                let prev_objs = hdr.object_count.load(Ordering::Relaxed) as usize;
                let prev_bytes = hdr.charged_bytes.load(Ordering::Relaxed);
                let live_young_objs = hdr.cycle_live_objects.load(Ordering::Relaxed) as usize;
                let live_young_bytes = hdr.cycle_live_bytes.load(Ordering::Relaxed);
                let prev_young_objs = prev_objs.saturating_sub(old_objs);
                let prev_young_bytes = prev_bytes.saturating_sub(old_bytes);

                if prev_young_objs == 0 && live_young_objs == 0 {
                    hdr.sweep_cycle_id.store(0, Ordering::Release);
                    hdr.tams_cycle_id.store(0, Ordering::Relaxed);
                    hdr.age.store(0, Ordering::Relaxed);
                    if old_objs == 0 {
                        local_empty.push(blk);
                    } else if hdr.count_old_lines() <= RECYCLE_LINE_LIMIT {
                        hdr.publish_swept_lines_with_old();
                        if hdr
                            .find_free_hole_at_least(FIRST_USABLE_LINE, MIN_PREFERRED_HOLE_BYTES)
                            .is_some()
                        {
                            local_recyclable.push(blk);
                        } else {
                            hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                        }
                    } else {
                        hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                    continue;
                }

                if hdr.has_drop_objects.load(Ordering::Acquire) {
                    let dead = Self::extract_dead_drop_entries(hdr, true);
                    for entry in dead {
                        self.destroy_dead_header(entry.header);
                    }
                }

                let dead_objs = prev_young_objs.saturating_sub(live_young_objs);
                let dead_bytes = prev_young_bytes.saturating_sub(live_young_bytes);
                swept_objects = swept_objects.saturating_add(dead_objs);
                swept_bytes = swept_bytes.saturating_add(dead_bytes);

                let new_total_objs = old_objs.saturating_add(live_young_objs);
                let new_total_bytes = old_bytes.saturating_add(live_young_bytes);
                hdr.object_count.store(
                    u32::try_from(new_total_objs).unwrap_or(u32::MAX),
                    Ordering::Relaxed,
                );
                hdr.charged_bytes.store(new_total_bytes, Ordering::Relaxed);
                hdr.sweep_cycle_id.store(0, Ordering::Release);
                hdr.tams_cycle_id.store(0, Ordering::Relaxed);

                if new_total_objs == 0 {
                    local_empty.push(blk);
                    continue;
                }

                let combined_live_lines = hdr.count_combined_live_lines();
                let mut promote_young = false;
                if live_young_objs == 0 {
                    hdr.age.store(0, Ordering::Relaxed);
                } else {
                    let next_age = hdr.age.fetch_add(1, Ordering::Relaxed).saturating_add(1);
                    if usize::from(next_age) >= promotion_age {
                        promote_young = true;
                    }
                }

                if promote_young || dead_objs > 0 {
                    let preserve_mask = hdr.expand_old_line_granule_mask();
                    let newly_promoted = self.sweep_and_optionally_promote_block_objects(
                        blk,
                        Some(&preserve_mask),
                        promote_young,
                    );
                    promoted_objects = promoted_objects.saturating_add(newly_promoted);
                    if promote_young {
                        promoted_bytes = promoted_bytes.saturating_add(live_young_bytes);
                    }
                }

                if promote_young {
                    hdr.age.store(0, Ordering::Relaxed);
                    if combined_live_lines <= OLD_RECYCLE_LINE_LIMIT {
                        hdr.merge_curr_into_old_lines(new_total_objs, new_total_bytes);
                        hdr.publish_swept_lines_with_old();
                        if hdr
                            .find_free_hole_at_least(FIRST_USABLE_LINE, MIN_PREFERRED_HOLE_BYTES)
                            .is_some()
                        {
                            local_recyclable.push(blk);
                        } else {
                            hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                        }
                    } else {
                        hdr.publish_swept_lines_with_old();
                        hdr.clear_old_lines();
                        hdr.generation.store(GEN_OLD, Ordering::Release);
                        if combined_live_lines <= RECYCLE_LINE_LIMIT {
                            local_old_recyclable.push(blk);
                        } else {
                            hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                        }
                    }
                } else {
                    hdr.publish_swept_lines_with_old();
                    if combined_live_lines <= RECYCLE_LINE_LIMIT
                        && hdr
                            .find_free_hole_at_least(FIRST_USABLE_LINE, MIN_PREFERRED_HOLE_BYTES)
                            .is_some()
                    {
                        local_recyclable.push(blk);
                    } else {
                        hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                }
                continue;
            }

            // 1. Drop/finalize any dead `DropEntry` objects in this block (outside locks!).
            if hdr.has_drop_objects.load(Ordering::Acquire) {
                let dead = Self::extract_dead_drop_entries(hdr, false);
                for entry in dead {
                    self.destroy_dead_header(entry.header);
                }
            }

            // 2. O(1) exact accounting diff between pre-sweep allocation and marked survivors!
            let prev_objs = hdr.object_count.load(Ordering::Relaxed) as usize;
            let prev_bytes = hdr.charged_bytes.load(Ordering::Relaxed);
            let live_objs = hdr.cycle_live_objects.load(Ordering::Relaxed) as usize;
            let live_bytes = hdr.cycle_live_bytes.load(Ordering::Relaxed);
            let dead_objs = prev_objs.saturating_sub(live_objs);
            let dead_bytes = prev_bytes.saturating_sub(live_bytes);

            swept_objects = swept_objects.saturating_add(dead_objs);
            swept_bytes = swept_bytes.saturating_add(dead_bytes);

            if kind == CollectionKind::Full && generation != GEN_YOUNG {
                let prev_old = if generation == GEN_MIXED {
                    hdr.old_charged_bytes.load(Ordering::Relaxed)
                } else {
                    prev_bytes
                };
                old_prev_bytes = old_prev_bytes.saturating_add(prev_old);
                if live_objs == 0 {
                    old_dead_bytes = old_dead_bytes.saturating_add(prev_old);
                } else if generation == GEN_OLD {
                    old_dead_bytes = old_dead_bytes.saturating_add(dead_bytes);
                } else {
                    old_dead_bytes =
                        old_dead_bytes.saturating_add(prev_old.saturating_sub(live_bytes));
                }
            }

            hdr.object_count.store(
                u32::try_from(live_objs).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            hdr.charged_bytes.store(live_bytes, Ordering::Relaxed);
            hdr.sweep_cycle_id.store(0, Ordering::Release);
            hdr.tams_cycle_id.store(0, Ordering::Relaxed);

            if live_objs == 0 {
                local_empty.push(blk);
            } else {
                // Only promote young blocks when they are dense (>= 50% live lines) OR
                // 100% survived (`dead_objs == 0`, e.g. boot/static blocks). Sparse young
                // blocks with dead objects keep recycling their empty lines in GEN_YOUNG instead
                // of bloating OLD and forcing Full GCs!
                let live_lines = hdr.count_live_lines();
                let mut current_gen = generation;
                let mut promote = false;
                if generation == GEN_YOUNG {
                    let next_age = hdr.age.fetch_add(1, Ordering::Relaxed).saturating_add(1);
                    let eligible_to_promote = dead_objs == 0 || live_lines >= 128;
                    if usize::from(next_age) >= promotion_age && eligible_to_promote {
                        current_gen = GEN_OLD;
                        promote = true;
                        promoted_bytes = promoted_bytes.saturating_add(live_bytes);
                    } else if !eligible_to_promote {
                        hdr.age.store(0, Ordering::Relaxed);
                    }
                } else if generation == GEN_MIXED {
                    // Full GC on `GEN_MIXED`: promote any remaining surviving young objects in
                    // the recycled holes before re-snapshotting `old_line_bitmap`.
                    promote = true;
                }
                if promote || dead_objs > 0 {
                    let newly_promoted =
                        self.sweep_and_optionally_promote_block_objects(blk, None, promote);
                    promoted_objects = promoted_objects.saturating_add(newly_promoted);
                }
                if current_gen == GEN_YOUNG {
                    hdr.publish_swept_lines();
                    if live_lines <= RECYCLE_LINE_LIMIT
                        && hdr
                            .find_free_hole_at_least(FIRST_USABLE_LINE, MIN_PREFERRED_HOLE_BYTES)
                            .is_some()
                    {
                        local_recyclable.push(blk);
                    } else {
                        hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                } else if live_lines <= OLD_RECYCLE_LINE_LIMIT {
                    // Sparse old/mixed block (`<= OLD_RECYCLE_LINE_LIMIT/248` live lines): pin old
                    // lines in `old_line_bitmap` and recycle free holes via `GEN_MIXED`!
                    old_live_bytes = old_live_bytes.saturating_add(live_bytes);
                    hdr.snapshot_old_lines(live_objs, live_bytes);
                    hdr.generation.store(GEN_MIXED, Ordering::Release);
                    hdr.age.store(0, Ordering::Relaxed);
                    hdr.publish_swept_lines();
                    if hdr
                        .find_free_hole_at_least(FIRST_USABLE_LINE, MIN_PREFERRED_HOLE_BYTES)
                        .is_some()
                    {
                        local_recyclable.push(blk);
                    } else {
                        hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                } else {
                    old_live_bytes = old_live_bytes.saturating_add(live_bytes);
                    hdr.clear_old_lines();
                    hdr.generation.store(GEN_OLD, Ordering::Release);
                    hdr.age.store(0, Ordering::Relaxed);
                    hdr.publish_swept_lines();
                    if live_lines <= RECYCLE_LINE_LIMIT {
                        local_old_recyclable.push(blk);
                    } else {
                        hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                    }
                }
            }
        }

        // Publish batch recyclable pools under one lock acquisition per sweep batch instead of
        // per block, eliminating sweep-worker mutex contention.
        self.arena.push_recyclable_blocks(&local_recyclable);
        self.arena.push_old_recyclable_blocks(&local_old_recyclable);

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
            cycle.cycle_swept_objects = cycle.cycle_swept_objects.saturating_add(swept_objects);
            cycle.cycle_promoted_bytes = cycle.cycle_promoted_bytes.saturating_add(promoted_bytes);
            cycle.cycle_old_prev_bytes = cycle.cycle_old_prev_bytes.saturating_add(old_prev_bytes);
            cycle.cycle_old_dead_bytes = cycle.cycle_old_dead_bytes.saturating_add(old_dead_bytes);
            cycle.cycle_old_live_bytes = cycle.cycle_old_live_bytes.saturating_add(old_live_bytes);
            cycle.active_sweepers = cycle.active_sweepers.saturating_sub(1);
            if cycle.stage == CycleStage::Sweeping
                && cycle.sweep_cursor >= cycle.sweep_blocks.len()
                && cycle.active_sweepers == 0
            {
                if let Some(started) = cycle.sweeping_started_at.take() {
                    let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    cycle.sweeping_ns = cycle.sweeping_ns.saturating_add(ns);
                    if self.config.diagnostics {
                        self.diagnostics.phase_sweeping.record_ns(ns);
                    }
                } else if self.config.diagnostics {
                    self.diagnostics.phase_sweeping.record_duration(None);
                }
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

    fn extract_dead_drop_entries(blk: &BlockHeader, preserve_old: bool) -> Vec<DropEntry> {
        let ptr = blk.drop_list.load(Ordering::Acquire);
        if ptr.is_null() {
            return Vec::new();
        }
        // SAFETY: `ptr` lives until arena teardown.
        let list = unsafe { &*ptr };
        let mut entries = lock(&list.entries);
        let mut dead = Vec::new();
        let mut idx = 0;
        while idx < entries.len() {
            let Some(&entry) = entries.get(idx) else {
                break;
            };
            // SAFETY: `entry.header` belongs to a live or just-died object inside `blk`.
            if preserve_old && unsafe { (&*entry.header).is_old() } {
                idx += 1;
                continue;
            }
            let offset = (entry.header as usize) & BLOCK_MASK;
            if blk.is_granule_marked(offset) {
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

    #[inline]
    fn object_total_size(&self, obj_hdr: *mut ObjectHeader) -> usize {
        // SAFETY: `obj_hdr` is a valid live object header during sweep.
        let hdr = unsafe { &*obj_hdr };
        if hdr.is_rust_gc() {
            rust_type_descriptor(hdr.type_id)
                .map_or(HEADER_SIZE, |desc| desc.total_size.max(HEADER_SIZE))
        } else {
            self.types
                .get_compiled(hdr.type_id)
                .map_or(HEADER_SIZE, |entry| {
                    entry
                        .descriptor
                        .total_alloc_size_from_header(hdr)
                        .max(HEADER_SIZE)
                })
        }
    }

    /// Vectorized O(1) bitmap sweep: clears all dead bits in `obj_start_bitmap` via SIMD
    /// `starts & (marks | preserve)` (zero per-object atomic RMWs!), optionally promoting
    /// newly surviving non-old objects and returning the count of newly promoted objects.
    fn sweep_and_optionally_promote_block_objects(
        &self,
        blk: *mut BlockHeader,
        preserve: Option<&[u64; 64]>,
        promote: bool,
    ) -> usize {
        // SAFETY: `blk` is a valid Immix block exclusively owned by sweep.
        let hdr = unsafe { &*blk };
        let base = blk.cast::<u8>();
        let mut live_words = [0u64; 64];
        crate::simd::sweep_granule_bitmaps(
            &hdr.obj_start_bitmap.0,
            &hdr.mark_bitmap.0,
            preserve,
            &mut live_words,
        );
        let mut newly_promoted = 0usize;
        if promote {
            for (word_idx, &live) in live_words.iter().enumerate() {
                let preserve_word = preserve.and_then(|p| p.get(word_idx)).copied().unwrap_or(0);
                let mut mask = live & !preserve_word;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    if (BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                        // SAFETY: `offset` came from `obj_start_bitmap` inside `blk`.
                        unsafe {
                            let obj_hdr = base.add(offset).cast::<ObjectHeader>();
                            let obj = &*obj_hdr;
                            if !obj.is_old() {
                                obj.set_old();
                                if !obj.is_rust_gc()
                                    && let Some(entry) = self.types.get_compiled(obj.type_id)
                                {
                                    entry.record_promotion();
                                    if !entry.is_leaf {
                                        hdr.has_ref_objects.store(true, Ordering::Release);
                                        let size = entry
                                            .descriptor
                                            .total_alloc_size_from_header(obj)
                                            .max(HEADER_SIZE);
                                        self.arena.mark_card_range_for_addr(obj_hdr, 0, size);
                                    }
                                } else {
                                    if !obj.is_rust_gc()
                                        || rust_type_descriptor(obj.type_id)
                                            .is_none_or(|desc| desc.may_contain_refs)
                                    {
                                        hdr.has_ref_objects.store(true, Ordering::Release);
                                    }
                                    let size = self.object_total_size(obj_hdr);
                                    self.arena.mark_card_range_for_addr(obj_hdr, 0, size);
                                }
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
    pub(super) fn finish_sweep_and_close_cycle(&self, kind: CollectionKind, cur_cycle: u64) {
        let finishing_start = crate::diagnostics::now();
        // 1. Reclaim empty Immix blocks back to arena in O(1).
        let empty = {
            let mut cycle = lock(&self.cycle);
            std::mem::take(&mut cycle.empty_blocks)
        };
        let decommit = kind == CollectionKind::Full;
        self.arena.reclaim_empty_blocks(&empty, decommit);

        // 2. Single-pass O(N) Arena LOS sweep (Native Unix), honoring G1-TAMS (`born_cycle_id < cur_cycle`).
        let promotion_age = self.effective_promotion_age();
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        let (
            mut los_swept_objs,
            mut los_swept_bytes,
            mut los_promoted,
            mut los_promoted_bytes,
            mut los_old_prev_bytes,
            mut los_old_dead_bytes,
        ) = {
            let res = self.arena.sweep_arena_los_spans(
                kind == CollectionKind::Full,
                cur_cycle,
                promotion_age,
                &self.types,
            );
            if !res.deferred_destroy.is_empty() {
                for &(_, obj_hdr) in &res.deferred_destroy {
                    self.destroy_dead_header(obj_hdr);
                }
                self.arena.reclaim_deferred_los_spans(
                    &res.deferred_destroy,
                    kind == CollectionKind::Full,
                );
            }
            (
                res.swept_objects,
                res.swept_bytes,
                res.promoted_objects,
                res.promoted_bytes,
                res.old_prev_bytes,
                res.old_dead_bytes,
            )
        };
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        let (
            mut los_swept_objs,
            mut los_swept_bytes,
            mut los_promoted,
            mut los_promoted_bytes,
            mut los_old_prev_bytes,
            mut los_old_dead_bytes,
        ) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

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
                if kind == CollectionKind::Full && entry.generation == GEN_OLD {
                    los_old_prev_bytes = los_old_prev_bytes.saturating_add(entry.charged_bytes);
                }
                let marked = entry.marked_cycle_id.load(Ordering::Acquire) == cur_cycle;
                if marked {
                    if entry.born_cycle_id != 0 && entry.born_cycle_id < cur_cycle {
                        entry.born_cycle_id = 0;
                    }
                    if entry.tams_cycle_id < cur_cycle {
                        entry.tams_cycle_id = 0;
                    }
                    if entry.generation == GEN_YOUNG {
                        entry.age = entry.age.saturating_add(1);
                        if usize::from(entry.age) >= promotion_age {
                            // SAFETY: `entry.header` is live.
                            let may_contain_refs = unsafe {
                                let h = &*entry.header;
                                h.set_old();
                                if !h.is_rust_gc()
                                    && let Some(tentry) = self.types.get_compiled(h.type_id)
                                {
                                    tentry.record_promotion();
                                    !tentry.is_leaf
                                } else {
                                    !h.is_rust_gc()
                                        || rust_type_descriptor(h.type_id)
                                            .is_none_or(|desc| desc.may_contain_refs)
                                }
                            };
                            if may_contain_refs {
                                // SAFETY: `entry.header` is live.
                                unsafe {
                                    (&*entry.header).mark_word.fetch_or(
                                        crate::header::EXTERNAL_LOS_DIRTY_BIT,
                                        Ordering::Release,
                                    );
                                }
                                entry.dirty_card.store(CARD_DIRTY, Ordering::Release);
                            }
                            entry.generation = GEN_OLD;
                            los_promoted += 1;
                            los_promoted_bytes =
                                los_promoted_bytes.saturating_add(entry.charged_bytes);
                        }
                    }
                    idx += 1;
                } else {
                    let removed = los.swap_remove(idx);
                    los_swept_objs += 1;
                    los_swept_bytes = los_swept_bytes.saturating_add(removed.charged_bytes);
                    if kind == CollectionKind::Full && removed.generation == GEN_OLD {
                        los_old_dead_bytes =
                            los_old_dead_bytes.saturating_add(removed.charged_bytes);
                    }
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

        if kind == CollectionKind::Full && self.has_class_unloading_hooks.load(Ordering::Acquire) {
            let hooks: Vec<std::sync::Arc<dyn super::ClassUnloadingHook>> = self
                .class_unloading_hooks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            for hook in hooks {
                hook.on_full_sweep_complete(self);
            }
        }

        if self.config.verify_heap {
            self.verify_heap_post_sweep(kind, cur_cycle);
        }

        // 5. Close cycle and update statistics & adaptive pacing.
        self.diagnostics
            .pending_barrier_records
            .store(0, Ordering::Relaxed);
        self.tams_cycle_id.store(0, Ordering::Release);
        let post_live = self.managed_bytes.load(Ordering::Relaxed);
        let post_committed_bytes = self.arena.committed_blocks().saturating_mul(BLOCK_SIZE);
        let limit = self.config.max_heap_bytes;
        let finishing_ns = finishing_start.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        if self.config.diagnostics {
            if finishing_start.is_some() {
                self.diagnostics.phase_finishing.record_ns(finishing_ns);
            } else {
                self.diagnostics.phase_finishing.record_duration(None);
            }
        }
        let max_ttsp_ns = self.handshake.take_cycle_max_ttsp_ns();
        let marked_now = self.objects_marked_total.load(Ordering::Relaxed);
        let used_after = self.managed_bytes.load(Ordering::Relaxed);
        let committed_after = self.committed_heap_bytes();
        let cumulative_now = self.cumulative_allocated.load(Ordering::Relaxed);
        let active_workers = self.active_worker_target().max(1);
        let effective_soft_limit = self.config.soft_max_heap_bytes.min(limit);
        let (
            cycle_started_at,
            used_before,
            committed_before,
            duration,
            summary,
            cycle_alloc_bytes,
            cycle_steps,
            cycle_promoted_bytes,
            cycle_old_prev_bytes,
            cycle_old_dead_bytes,
            cycle_old_live_bytes,
        ) = {
            let cycle = lock(&self.cycle);
            let started_at = cycle.started_at;
            let used_before = cycle.used_before;
            let committed_before = cycle.committed_before;
            let cycle_alloc_bytes = cumulative_now.saturating_sub(cycle.cycle_alloc_bytes_start);
            let cycle_steps = cycle.cycle_steps.max(1);
            let cycle_promoted_bytes = cycle
                .cycle_promoted_bytes
                .saturating_add(los_promoted_bytes);
            let cycle_old_prev_bytes = cycle
                .cycle_old_prev_bytes
                .saturating_add(los_old_prev_bytes);
            let cycle_old_dead_bytes = cycle
                .cycle_old_dead_bytes
                .saturating_add(los_old_dead_bytes);
            let cycle_old_live_bytes = cycle.cycle_old_live_bytes.saturating_add(
                los_old_prev_bytes
                    .saturating_sub(los_old_dead_bytes)
                    .saturating_add(los_promoted_bytes),
            );
            let elapsed = started_at.map(|s| s.elapsed());
            let total_ns = elapsed.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
            let summary = crate::diagnostics::CycleSummary {
                cycle_id: cur_cycle,
                kind,
                trigger: cycle.trigger,
                begin_cycle_ns: cycle.begin_cycle_ns,
                root_scan_ns: cycle.root_scan_ns,
                marking_ns: cycle.marking_ns,
                remark_ns: cycle.remark_ns,
                ref_process_ns: cycle.ref_process_ns,
                sweeping_ns: cycle.sweeping_ns,
                finishing_ns,
                total_ns,
                handshake_count: cycle.cycle_handshakes,
                max_ttsp_ns,
                objects_marked: marked_now.saturating_sub(cycle.cycle_marked_objects_start),
                objects_swept: cycle.cycle_swept_objects.saturating_add(los_swept_objs),
                bytes_freed: cycle.cycle_freed_bytes.saturating_add(los_swept_bytes),
                live_before: used_before,
                live_after: used_after,
                committed_after,
                pages_scanned: cycle.cycle_pages_scanned,
                assist_steps: cycle.cycle_assist_steps,
                active_workers,
            };
            (
                started_at,
                used_before,
                committed_before,
                elapsed,
                summary,
                cycle_alloc_bytes,
                cycle_steps,
                cycle_promoted_bytes,
                cycle_old_prev_bytes,
                cycle_old_dead_bytes,
                cycle_old_live_bytes,
            )
        };
        let old_gen_after = match kind {
            CollectionKind::Full => {
                let reconciled = cycle_old_live_bytes.min(used_after);
                self.old_gen_bytes.store(reconciled, Ordering::Relaxed);
                reconciled
            }
            CollectionKind::Young => self
                .old_gen_bytes
                .fetch_add(cycle_promoted_bytes, Ordering::Relaxed)
                .saturating_add(cycle_promoted_bytes)
                .min(used_after),
        };
        let old_mortality_ppm =
            (kind == CollectionKind::Full && cycle_old_prev_bytes > 0).then(|| {
                let dead = cycle_old_dead_bytes.min(cycle_old_prev_bytes);
                u64::try_from(
                    (dead as u128)
                        .saturating_mul(1_000_000)
                        .checked_div(cycle_old_prev_bytes as u128)
                        .unwrap_or(0),
                )
                .unwrap_or(1_000_000)
            });
        if kind == CollectionKind::Full {
            self.types
                .update_pretenuring(old_mortality_ppm.unwrap_or(0));
        }
        if self.config.diagnostics {
            match kind {
                CollectionKind::Young => {
                    self.diagnostics.young_cycle_total.record_duration(duration);
                }
                CollectionKind::Full => {
                    self.diagnostics.full_cycle_total.record_duration(duration);
                }
            }
        }
        lock(&self.recent_cycles).push(summary);
        let ended_at = crate::diagnostics::now();

        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        if let Some(recorder) = &self.pause_recorder {
            recorder.collection_completed();
        }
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
        let pacing_out = {
            let mut pacing = lock(&self.pacing);
            pacing.on_cycle_complete(
                &self.config,
                crate::pacing::CycleCompletionInput {
                    kind,
                    duration_ns: duration.map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
                    now: ended_at,
                    used_before,
                    used_after,
                    committed_after,
                    old_gen_bytes: old_gen_after,
                    promoted_bytes: cycle_promoted_bytes,
                    old_mortality_ppm,
                    pages_scanned: summary.pages_scanned,
                    assist_steps: summary.assist_steps,
                    cycle_alloc_bytes,
                    cycle_steps,
                    active_workers,
                    max_auto_workers: self.max_auto_workers,
                    cumulative_allocated: cumulative_now,
                },
            )
        };
        self.publish_pacing_thresholds(pacing_out.thresholds);
        self.effective_promotion_age
            .store(pacing_out.effective_promotion_age, Ordering::Relaxed);
        self.ihop_bytes
            .store(pacing_out.ihop_bytes, Ordering::Relaxed);
        let prev_workers = self
            .active_worker_target
            .swap(pacing_out.active_worker_target, Ordering::AcqRel);
        if pacing_out.active_worker_target > prev_workers {
            self.ensure_workers_for_target(pacing_out.active_worker_target);
        }
        if pacing_out.should_trim_rss {
            let _ = self
                .arena
                .trim_idle_blocks_to_target(pacing_out.trim_keep_bytes);
        } else if kind == CollectionKind::Full {
            self.arena.decommit_dirty_free_spans();
        }

        // Publish `CycleStage::Idle` and advance cycle generation ONLY AFTER all statistics,
        // telemetry, and pacing updates are committed so callers returning from `collect_full()`
        // always observe consistent `statistics()`, `recent_cycles()`, and `scheduling_statistics()`.
        {
            let mut cycle = lock(&self.cycle);
            cycle.stage = CycleStage::Idle;
            self.active_mark_barriers.store(0, Ordering::SeqCst);
            self.cycle_active.store(false, Ordering::Release);
            cycle.total_generation += 1;
            match kind {
                CollectionKind::Full => {
                    cycle.full_generation += 1;
                    cycle.young_since_full = 0;
                }
                CollectionKind::Young => {
                    cycle.young_since_full += 1;
                    let is_default_interval = self.config.full_collection_interval
                        == crate::config::DEFAULT_FULL_COLLECTION_INTERVAL;
                    let interval_due = self.config.full_collection_interval > 0
                        && if is_default_interval {
                            cycle.young_since_full
                                >= self.config.full_collection_interval.saturating_mul(2)
                        } else {
                            cycle.young_since_full >= self.config.full_collection_interval
                        };
                    let hard_occupancy = self.config.allocation_threshold != usize::MAX
                        && effective_soft_limit != usize::MAX
                        && (post_live > crate::pacing::mul_percent(effective_soft_limit, 88)
                            || (cycle.young_since_full >= 4
                                && (post_live
                                    > crate::pacing::mul_percent(effective_soft_limit, 80)
                                    || (effective_soft_limit >= BLOCK_SIZE * 4
                                        && post_committed_bytes
                                            >= crate::pacing::mul_percent(
                                                effective_soft_limit,
                                                85,
                                            )))));
                    let occupancy_due = pacing_out.should_trigger_old_gc || hard_occupancy;
                    if interval_due || occupancy_due {
                        cycle.pending_full = true;
                        cycle.pending_trigger = if interval_due && !occupancy_due {
                            crate::diagnostics::CycleTriggerReason::FullInterval
                        } else {
                            crate::diagnostics::CycleTriggerReason::HeapOccupancy
                        };
                    }
                }
            }
            self.cycle_cv.notify_all();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Configuration, Gc, GcWeak, ReferenceKind, Trace};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    #[repr(align(64))]
    struct ExtLeaf([u64; 8]);
    // SAFETY: `ExtLeaf` contains no GC references.
    unsafe impl Trace for ExtLeaf {
        fn may_contain_gc_references() -> bool {
            false
        }
        fn trace(&self, _collector: &GarbageCollector) {}
    }

    #[repr(align(64))]
    struct ExtWithRef {
        child: Option<Gc<u64>>,
        _pad: [u64; 6],
    }
    // SAFETY: `ExtWithRef` traces `child`.
    unsafe impl Trace for ExtWithRef {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }
    }

    struct DropTrack {
        dropped: Arc<AtomicUsize>,
    }
    // SAFETY: `DropTrack` contains no GC references.
    unsafe impl Trace for DropTrack {
        fn may_contain_gc_references() -> bool {
            false
        }
        fn trace(&self, _collector: &GarbageCollector) {}
    }
    impl Drop for DropTrack {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct FinTrack(Arc<AtomicBool>);
    // SAFETY: `FinTrack` contains no GC references.
    unsafe impl Trace for FinTrack {
        fn may_contain_gc_references() -> bool {
            false
        }
        fn trace(&self, _collector: &GarbageCollector) {}
    }
    impl crate::Finalize for FinTrack {
        fn finalize(&self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn sweep_covers_gen_mixed_drop_entries_ext_los_promotion_weak_old_and_reclaim_hooks() {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .promotion_age(1)
                .full_collection_interval(2)
                .diagnostics(true)
                .build(),
        );
        let reclaimed_handles = Arc::new(AtomicUsize::new(0));
        let rh = Arc::clone(&reclaimed_handles);
        gc.register_handle_reclaim_hook(Arc::new(move |_id| {
            rh.fetch_add(1, Ordering::Relaxed);
        }));
        gc.destroy_dead_header(std::ptr::null_mut());

        let dropped = Arc::new(AtomicUsize::new(0));
        // Allocate a surviving DropTrack + External LOS (leaf & ref-bearing) + weak target.
        let survivor_drop = Gc::with_collector(
            &gc,
            DropTrack {
                dropped: Arc::clone(&dropped),
            },
        )
        .into_rooted();
        let ext_leaf = Gc::with_collector(&gc, ExtLeaf([1; 8])).into_rooted();
        let ext_ref = Gc::with_collector(
            &gc,
            ExtWithRef {
                child: None,
                _pad: [0; 6],
            },
        )
        .into_rooted();
        let weak_target = Gc::with_collector(&gc, 777u64).into_rooted();
        let weak_handle = GcWeak::new(&weak_target, ReferenceKind::Weak, 0);

        // First Young GC promotes `survivor_drop` (turning its sparse block into `GEN_MIXED`),
        // promotes `ext_leaf` and `ext_ref`, and updates `weak_handle`'s `target_old` flag.
        gc.collect_young();
        while !gc.step() {}

        // Second Young GC sweeps the `GEN_MIXED` block when `prev_young_objs == 0 && live_young_objs == 0`!
        gc.collect_young();
        while !gc.step() {}

        // Allocate fresh dead & surviving DropTrack objects into the recycled holes of the `GEN_MIXED`
        // block plus a registered handle object whose drop triggers `handle_reclaim_hooks`.
        let temp_handle_obj = Gc::with_collector(&gc, 123u64).into_rooted();
        let _hid = temp_handle_obj.as_handle_i64();
        drop(temp_handle_obj);
        let dead_drop = Gc::with_collector(
            &gc,
            DropTrack {
                dropped: Arc::clone(&dropped),
            },
        )
        .into_rooted();
        let live_young_drop = Gc::with_collector(
            &gc,
            DropTrack {
                dropped: Arc::clone(&dropped),
            },
        )
        .into_rooted();
        drop(dead_drop);

        // Young GC sweeps dead young DropEntry while preserving old `survivor_drop` in `GEN_MIXED`,
        // and promotes `live_young_drop` inside `GEN_MIXED`!
        gc.collect_young();
        while !gc.step() {}
        assert!(dropped.load(Ordering::Relaxed) >= 1);
        assert!(reclaimed_handles.load(Ordering::Relaxed) >= 1);

        // Now drop old External LOS objects and run Full GC to cover External LOS `old_prev_bytes`/`old_dead_bytes`
        // and `GEN_MIXED` Full GC sweep + `diagnostics` + `recent_cycles`.
        drop(ext_leaf);
        drop(ext_ref);
        drop(survivor_drop);
        drop(live_young_drop);
        drop(weak_target);
        let finalized = Arc::new(AtomicBool::new(false));
        let fin_obj = Gc::with_collector_and_finalizer(&gc, FinTrack(Arc::clone(&finalized)));
        drop(fin_obj);

        gc.collect_full().expect("full gc");
        assert!(finalized.load(Ordering::Relaxed));
        assert!(weak_handle.is_cleared());
        let _ = gc.diagnostics();
    }
}
