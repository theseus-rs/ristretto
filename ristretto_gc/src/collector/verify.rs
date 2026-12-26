//! Opt-in runtime heap-invariant verifier for concurrent GC correctness testing.
//!
//! Validates structural, reachability, bitmap, card-table, and accounting invariants at
//! cycle boundaries (`ConfigurationBuilder::verify_heap(true)`) or on demand via
//! [`GarbageCollector::verify_heap`].

use super::{CollectionKind, GarbageCollector, lock};
use crate::arena::{
    BLOCK_HEADER_SIZE, BLOCK_SIZE, BLOCK_STATE_ALLOCATING, BlockHeader, FIRST_USABLE_LINE,
    GEN_MIXED, GEN_OLD, GEN_YOUNG, LINE_SHIFT, LINES_PER_BLOCK,
};
use crate::error::{Error, Result};
use crate::header::{FlatObjectKind, ObjectHeader, rust_type_descriptor};
use std::sync::atomic::{AtomicPtr, Ordering};

/// Summary returned by [`GarbageCollector::verify_heap`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeapVerificationReport {
    /// Active Immix blocks inspected.
    pub blocks_checked: usize,
    /// Active Arena and External LOS objects inspected.
    pub los_checked: usize,
    /// Total live objects validated.
    pub objects_checked: usize,
    /// Total outgoing flat JVM reference edges validated.
    pub edges_checked: usize,
    /// Old-to-young reference edges verified against dirty cards.
    pub old_to_young_edges_checked: usize,
}

const HEADER_LINES_MASK: u64 = (1u64 << FIRST_USABLE_LINE) - 1;

impl GarbageCollector {
    /// Verifies heap structural, referential, card-table, and accounting invariants.
    ///
    /// Intended for quiescent points in tests and diagnostics (when no other thread is
    /// mid-write-barrier between a field store and its card mark).
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] with a detailed diagnostic message if any heap
    /// invariant is violated.
    pub fn verify_heap(&self) -> Result<HeapVerificationReport> {
        self.verify_heap_inner(true, 0)
    }

    /// Runs post-mark / pre-sweep verification when `config.verify_heap` is enabled.
    ///
    /// # Panics
    /// Panics with a detailed invariant violation report if corruption is detected.
    #[expect(
        clippy::panic,
        reason = "opt-in heap verifier panics immediately on GC corruption to pinpoint failures"
    )]
    pub(super) fn verify_heap_post_mark(&self, kind: CollectionKind, cycle_id: u64) {
        if let Err(err) = self.check_post_mark_invariants(kind, cycle_id) {
            panic!(
                "GC post-mark heap verification failed (kind={kind:?}, cycle={cycle_id}): {err}"
            );
        }
    }

    /// Runs post-sweep verification when `config.verify_heap` is enabled.
    ///
    /// # Panics
    /// Panics with a detailed invariant violation report if corruption is detected.
    #[expect(
        clippy::panic,
        reason = "opt-in heap verifier panics immediately on GC corruption to pinpoint failures"
    )]
    pub(super) fn verify_heap_post_sweep(&self, kind: CollectionKind, cycle_id: u64) {
        // Post-sweep verification executes concurrently with mutators (including unregistered
        // threads allocating via the fallback TLAB), so validate structural, line-segregation,
        // and non-dangling-edge invariants here; strict quiescent accounting and card-table
        // checks run in `verify_heap()`.
        if let Err(err) = self.verify_heap_inner(false, cycle_id) {
            panic!(
                "GC post-sweep heap verification failed (kind={kind:?}, cycle={cycle_id}): {err}"
            );
        }
    }

    fn check_post_mark_invariants(&self, kind: CollectionKind, cycle_id: u64) -> Result<()> {
        let sweep_blocks: Vec<*mut BlockHeader> = lock(&self.cycle).sweep_blocks.clone();
        for blk in sweep_blocks {
            let blk_addr = blk as usize;
            // SAFETY: `blk` is snapshotted in `sweep_blocks` and cannot be freed before Sweep.
            let hdr = unsafe { &*blk };
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                continue;
            }
            if hdr.sweep_cycle_id.load(Ordering::Acquire) != cycle_id {
                continue;
            }
            // 1. Header lines must stay permanently reserved in `prev_line_bitmap[0]`.
            let prev0 = hdr.prev_line_bitmap[0].load(Ordering::Acquire);
            if (prev0 & HEADER_LINES_MASK) != HEADER_LINES_MASK {
                return Err(Error::InvalidPointer(format!(
                    "block {blk_addr:#x} lost reserved header lines in prev_line_bitmap[0]: {prev0:#x}"
                )));
            }
            // 1b. Green Tea invariant: no page may remain queued after marking closes.
            let queued = hdr.page_queued.load(Ordering::Acquire);
            if queued != 0 {
                return Err(Error::InvalidPointer(format!(
                    "block {blk_addr:#x}: Green Tea page_queued non-zero ({queued:#x}) after close_mark_barriers"
                )));
            }
            // 1c. `GEN_MIXED` line-segregation invariant during Young GC: newly marked young lines
            // must never overlap pinned old lines in `old_line_bitmap`.
            if kind == CollectionKind::Young && hdr.generation.load(Ordering::Acquire) == GEN_MIXED
            {
                for word_idx in 0..4 {
                    let curr = hdr
                        .curr_line_bitmap
                        .get(word_idx)
                        .map_or(0, |w| w.load(Ordering::Acquire));
                    let old = hdr
                        .old_line_bitmap
                        .get(word_idx)
                        .map_or(0, |w| w.load(Ordering::Acquire));
                    if (curr & old) != 0 {
                        return Err(Error::InvalidPointer(format!(
                            "block {blk_addr:#x} line word {word_idx}: GEN_MIXED Young curr_line_bitmap ({curr:#x}) overlaps old_line_bitmap ({old:#x})"
                        )));
                    }
                }
            }
            let base = blk.cast::<u8>();
            for (word_idx, ((mark_slot, scan_slot), start_slot)) in hdr
                .mark_bitmap
                .iter()
                .zip(hdr.scanned_bitmap.iter())
                .zip(hdr.obj_start_bitmap.iter())
                .enumerate()
            {
                let marks = mark_slot.load(Ordering::Acquire);
                let scanned = scan_slot.load(Ordering::Acquire);
                let starts = start_slot.load(Ordering::Acquire);
                // 2. Every marked granule must be a recorded valid object start.
                if (marks & !starts) != 0 {
                    return Err(Error::InvalidPointer(format!(
                        "block {blk_addr:#x} word {word_idx}: mark_bitmap ({marks:#x}) not subset of obj_start_bitmap ({starts:#x})"
                    )));
                }
                // 2b. Green Tea invariant: every marked granule must have been scanned.
                if (marks & !scanned) != 0 {
                    return Err(Error::InvalidPointer(format!(
                        "block {blk_addr:#x} word {word_idx}: UNSCANNED Green Tea granules (mark={marks:#x}, scanned={scanned:#x})"
                    )));
                }
                let mut mask = marks;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    if !(BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                        return Err(Error::InvalidPointer(format!(
                            "block {blk_addr:#x}: marked granule at out-of-range offset {offset}"
                        )));
                    }
                    // SAFETY: `offset` is a marked object start inside `blk`.
                    let obj_hdr = unsafe { base.add(offset).cast::<ObjectHeader>() };
                    // 3. Verify type metadata and line marks covering this object.
                    let total_size = self.verified_object_size(obj_hdr)?;
                    Self::verify_lines_marked(blk_addr, hdr, offset, total_size)?;
                    // 4. Verify every outgoing flat JVM reference points to a live active object.
                    self.verify_flat_edges_live(obj_hdr, kind, cycle_id)?;
                }
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "validates Immix blocks, Arena LOS, External LOS, cards, and accounting together"
    )]
    fn verify_heap_inner(
        &self,
        check_quiescent_strict: bool,
        cur_cycle: u64,
    ) -> Result<HeapVerificationReport> {
        let mut report = HeapVerificationReport::default();
        let mut counted_objects = 0usize;
        let mut counted_bytes = 0usize;

        // 1. Validate all active Immix blocks.
        let blocks = self.arena.snapshot_active_blocks();
        for blk in blocks {
            let blk_addr = blk as usize;
            // SAFETY: `blk` was snapshotted from active arena blocks.
            let hdr = unsafe { &*blk };
            report.blocks_checked += 1;

            let prev0 = hdr.prev_line_bitmap[0].load(Ordering::Acquire);
            if (prev0 & HEADER_LINES_MASK) != HEADER_LINES_MASK {
                return Err(Error::InvalidPointer(format!(
                    "block {blk_addr:#x}: missing header lines mask in prev_line_bitmap[0]={prev0:#x}"
                )));
            }

            let is_allocating = hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING;
            if is_allocating && !check_quiescent_strict {
                continue;
            }
            let generation = hdr.generation.load(Ordering::Acquire);
            if generation != GEN_MIXED {
                let old_lines = hdr.count_old_lines();
                let old_objs = hdr.old_live_objects.load(Ordering::Acquire);
                let old_bytes = hdr.old_charged_bytes.load(Ordering::Acquire);
                if old_lines != 0 || old_objs != 0 || old_bytes != 0 {
                    return Err(Error::InvalidPointer(format!(
                        "block {blk_addr:#x} gen={generation}: non-zero GEN_MIXED metadata (old_lines={old_lines}, old_objs={old_objs}, old_bytes={old_bytes})"
                    )));
                }
            }
            let base = blk.cast::<u8>();
            let mut block_objs = 0usize;
            let mut block_old_objs = 0usize;

            for (word_idx, start_slot) in hdr.obj_start_bitmap.iter().enumerate() {
                let mut starts = start_slot.load(Ordering::Acquire);
                while starts != 0 {
                    let bit = starts.trailing_zeros() as usize;
                    starts &= starts - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    if !(BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                        return Err(Error::InvalidPointer(format!(
                            "block {blk_addr:#x}: invalid object start offset {offset}"
                        )));
                    }
                    // SAFETY: `offset` came from `obj_start_bitmap` inside active `blk`.
                    let obj_hdr = unsafe { base.add(offset).cast::<ObjectHeader>() };
                    let obj_size = self.verified_object_size(obj_hdr)?;
                    // SAFETY: `obj_hdr` was just validated as an active header inside `blk`.
                    let obj_is_old = unsafe { (&*obj_hdr).is_old() };
                    match generation {
                        GEN_YOUNG if obj_is_old => {
                            return Err(Error::InvalidPointer(format!(
                                "block {blk_addr:#x} offset {offset}: OLD object found in GEN_YOUNG block"
                            )));
                        }
                        GEN_OLD if !obj_is_old => {
                            return Err(Error::InvalidPointer(format!(
                                "block {blk_addr:#x} offset {offset}: YOUNG object found in GEN_OLD block"
                            )));
                        }
                        GEN_MIXED => {
                            let start_line = (offset >> LINE_SHIFT).max(FIRST_USABLE_LINE);
                            let end_byte = offset
                                .saturating_add(obj_size)
                                .saturating_sub(1)
                                .min(BLOCK_SIZE - 1);
                            let end_line = (end_byte >> LINE_SHIFT).min(LINES_PER_BLOCK - 1);
                            for line_idx in start_line..=end_line {
                                if hdr.is_old_line(line_idx) != obj_is_old {
                                    return Err(Error::InvalidPointer(format!(
                                        "block {blk_addr:#x} offset {offset}: GEN_MIXED line-segregation violation on line {line_idx} (obj_is_old={obj_is_old}, is_old_line={})",
                                        hdr.is_old_line(line_idx)
                                    )));
                                }
                            }
                            if obj_is_old {
                                block_old_objs += 1;
                            }
                        }
                        _ => {}
                    }
                    block_objs += 1;
                    report.objects_checked += 1;

                    // Validate all outgoing flat JVM edges and generational card invariants.
                    self.verify_flat_edges_structural(
                        obj_hdr,
                        obj_is_old,
                        check_quiescent_strict,
                        &mut report,
                    )?;
                }
            }

            if generation == GEN_MIXED {
                let recorded_old = hdr.old_live_objects.load(Ordering::Acquire) as usize;
                if recorded_old != block_old_objs {
                    return Err(Error::InvalidPointer(format!(
                        "block {blk_addr:#x}: GEN_MIXED old_live_objects mismatch (recorded={recorded_old}, bitmap={block_old_objs})"
                    )));
                }
            }

            if check_quiescent_strict && !is_allocating {
                let recorded_objs = hdr.object_count.load(Ordering::Acquire) as usize;
                if recorded_objs != block_objs {
                    return Err(Error::InvalidPointer(format!(
                        "block {blk_addr:#x}: object_count mismatch (recorded={recorded_objs}, bitmap={block_objs})"
                    )));
                }
            }
            counted_objects =
                counted_objects.saturating_add(hdr.object_count.load(Ordering::Acquire) as usize);
            counted_bytes = counted_bytes.saturating_add(hdr.charged_bytes.load(Ordering::Acquire));
        }

        // 2. Validate Arena LOS spans (64-bit Unix).
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let spans = self.arena.snapshot_arena_los_spans();
            for (span, obj_hdr) in spans {
                if !check_quiescent_strict && cur_cycle != 0 && span.born_cycle_id >= cur_cycle {
                    continue;
                }
                report.los_checked += 1;
                report.objects_checked += 1;
                counted_objects = counted_objects.saturating_add(1);
                counted_bytes = counted_bytes.saturating_add(span.charged_bytes);
                let _ = self.verified_object_size(obj_hdr)?;
                // SAFETY: `obj_hdr` is an active Arena LOS header.
                let blk = unsafe { BlockHeader::from_interior_ptr(obj_hdr.cast::<u8>()) };
                // SAFETY: `blk` is the head block of `span`.
                let is_old = unsafe { (&*blk).generation.load(Ordering::Acquire) == GEN_OLD };
                self.verify_flat_edges_structural(
                    obj_hdr,
                    is_old,
                    check_quiescent_strict,
                    &mut report,
                )?;
            }
        }

        // 3. Validate External LOS entries.
        let ext_snapshot: Vec<(*mut ObjectHeader, bool, usize, u64)> = {
            let los = lock(&self.arena.external_los);
            los.iter()
                .map(|entry| {
                    (
                        entry.header,
                        entry.generation == GEN_OLD,
                        entry.charged_bytes,
                        entry.born_cycle_id,
                    )
                })
                .collect()
        };
        for (obj_hdr, is_old, charged, born_cycle_id) in ext_snapshot {
            if !check_quiescent_strict && cur_cycle != 0 && born_cycle_id >= cur_cycle {
                continue;
            }
            report.los_checked += 1;
            report.objects_checked += 1;
            counted_objects = counted_objects.saturating_add(1);
            counted_bytes = counted_bytes.saturating_add(charged);
            let _ = self.verified_object_size(obj_hdr)?;
            self.verify_flat_edges_structural(
                obj_hdr,
                is_old,
                check_quiescent_strict,
                &mut report,
            )?;
        }

        // 4. Quiescent accounting sanity check (allowing unflushed local TLAB counters only
        //    if a TLAB still holds an active allocating block).
        if check_quiescent_strict {
            let any_allocating = self.arena.snapshot_active_blocks().into_iter().any(|blk| {
                // SAFETY: active arena block.
                unsafe { (&*blk).state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING }
            });
            if !any_allocating {
                let global_objs = self.live_objects.load(Ordering::Acquire);
                let global_bytes = self.managed_bytes.load(Ordering::Acquire);
                if counted_objects != global_objs {
                    return Err(Error::InvalidPointer(format!(
                        "live_objects mismatch: counted={counted_objects}, global={global_objs}"
                    )));
                }
                if counted_bytes != global_bytes {
                    return Err(Error::InvalidPointer(format!(
                        "managed_bytes mismatch: counted={counted_bytes}, global={global_bytes}"
                    )));
                }
            }
        }

        Ok(report)
    }

    fn verified_object_size(&self, obj_hdr: *mut ObjectHeader) -> Result<usize> {
        let obj_addr = obj_hdr as usize;
        // SAFETY: `obj_hdr` comes from an active block/LOS entry.
        let hdr = unsafe { &*obj_hdr };
        if hdr.is_rust_gc() {
            let desc = rust_type_descriptor(hdr.type_id).ok_or_else(|| {
                Error::InvalidPointer(format!(
                    "object {obj_addr:#x}: unknown rust type_id {}",
                    hdr.type_id
                ))
            })?;
            Ok(desc.total_size)
        } else {
            let desc = self.types.get(hdr.type_id).ok_or_else(|| {
                Error::InvalidPointer(format!(
                    "object {obj_addr:#x}: unknown flat JVM type_id {}",
                    hdr.type_id
                ))
            })?;
            Ok(desc.total_alloc_size_from_header(hdr))
        }
    }

    fn verify_lines_marked(
        blk_addr: usize,
        hdr: &BlockHeader,
        offset: usize,
        size: usize,
    ) -> Result<()> {
        if size == 0 || offset >= BLOCK_SIZE {
            return Ok(());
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
            let word = hdr
                .curr_line_bitmap
                .get(word_idx)
                .map_or(0, |slot| slot.load(Ordering::Acquire));
            if (word & bit) == 0 {
                return Err(Error::InvalidPointer(format!(
                    "block {blk_addr:#x} offset {offset}: line {line_idx} not marked in curr_line_bitmap"
                )));
            }
        }
        Ok(())
    }

    fn verify_flat_edges_live(
        &self,
        obj_hdr: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u64,
    ) -> Result<()> {
        let obj_addr = obj_hdr as usize;
        // SAFETY: `obj_hdr` is a verified active object header.
        let hdr = unsafe { &*obj_hdr };
        if hdr.is_rust_gc() {
            return Ok(());
        }
        let Some(desc) = self.types.get(hdr.type_id) else {
            return Ok(());
        };
        match desc.kind {
            FlatObjectKind::Instance => {
                let skip_referent = desc.reference_kind.is_some();
                let base = obj_hdr.cast::<u8>();
                for &off in &desc.ref_offsets {
                    if skip_referent && off == desc.referent_offset {
                        continue;
                    }
                    // SAFETY: `off` is a valid reference field offset.
                    let slot =
                        unsafe { &*base.add(off as usize).cast::<AtomicPtr<ObjectHeader>>() };
                    let child = slot.load(Ordering::Acquire);
                    if !child.is_null() {
                        let child_addr = child as usize;
                        if !self.arena.is_active_header(child) {
                            return Err(Error::InvalidPointer(format!(
                                "marked object {obj_addr:#x} field +{off} points to inactive header {child_addr:#x}"
                            )));
                        }
                        if !self.is_live_for_cycle(child, kind, cycle_id) {
                            return Err(Error::InvalidPointer(format!(
                                "marked object {obj_addr:#x} field +{off} points to UNMARKED header {child_addr:#x} (kind={kind:?}, cycle={cycle_id})"
                            )));
                        }
                    }
                }
            }
            FlatObjectKind::ReferenceArray => {
                let len = hdr.aux as usize;
                let base = ObjectHeader::payload_ptr(obj_hdr).cast::<AtomicPtr<ObjectHeader>>();
                for idx in 0..len {
                    // SAFETY: `idx < len` within the inline reference array.
                    let child = unsafe { (&*base.add(idx)).load(Ordering::Acquire) };
                    if !child.is_null() {
                        let child_addr = child as usize;
                        if !self.arena.is_active_header(child) {
                            return Err(Error::InvalidPointer(format!(
                                "marked ref array {obj_addr:#x}[{idx}] points to inactive header {child_addr:#x}"
                            )));
                        }
                        if !self.is_live_for_cycle(child, kind, cycle_id) {
                            return Err(Error::InvalidPointer(format!(
                                "marked ref array {obj_addr:#x}[{idx}] points to UNMARKED header {child_addr:#x} (kind={kind:?}, cycle={cycle_id})"
                            )));
                        }
                    }
                }
            }
            FlatObjectKind::PrimitiveArray { .. } => {}
        }
        Ok(())
    }

    fn verify_flat_edges_structural(
        &self,
        obj_hdr: *mut ObjectHeader,
        is_old_owner: bool,
        check_cards: bool,
        report: &mut HeapVerificationReport,
    ) -> Result<()> {
        let obj_addr = obj_hdr as usize;
        // SAFETY: `obj_hdr` is a verified active object header.
        let hdr = unsafe { &*obj_hdr };
        if hdr.is_rust_gc() {
            return Ok(());
        }
        let Some(desc) = self.types.get(hdr.type_id) else {
            return Ok(());
        };
        let check_one = |slot_addr: usize,
                         child: *mut ObjectHeader,
                         report: &mut HeapVerificationReport|
         -> Result<()> {
            if child.is_null() {
                return Ok(());
            }
            report.edges_checked += 1;
            let child_addr = child as usize;
            if !self.arena.is_active_header(child) {
                return Err(Error::InvalidPointer(format!(
                    "live object {obj_addr:#x} slot {slot_addr:#x} points to reclaimed/inactive header {child_addr:#x}"
                )));
            }
            if check_cards && is_old_owner {
                // SAFETY: `child` was just verified active.
                let child_is_young = unsafe { !(&*child).is_old() };
                if child_is_young {
                    report.old_to_young_edges_checked += 1;
                    // SAFETY: `obj_hdr` is an active managed object header.
                    let dirty = unsafe { self.arena.is_card_dirty_for_addr(obj_hdr, slot_addr) };
                    if !dirty {
                        return Err(Error::InvalidPointer(format!(
                            "GENERATIONAL CARD VIOLATION: OLD object {obj_addr:#x} slot {slot_addr:#x} references YOUNG object {child_addr:#x} on a CLEAN card"
                        )));
                    }
                }
            }
            Ok(())
        };

        match desc.kind {
            FlatObjectKind::Instance => {
                let skip_referent = desc.reference_kind.is_some();
                let base = obj_hdr.cast::<u8>();
                for &off in &desc.ref_offsets {
                    if skip_referent && off == desc.referent_offset {
                        continue;
                    }
                    // SAFETY: `off` is a valid reference field offset.
                    let slot_ptr = unsafe { base.add(off as usize) };
                    // SAFETY: aligned pointer field inside active instance.
                    let child = unsafe {
                        (&*slot_ptr.cast::<AtomicPtr<ObjectHeader>>()).load(Ordering::Acquire)
                    };
                    check_one(slot_ptr as usize, child, report)?;
                }
            }
            FlatObjectKind::ReferenceArray => {
                let len = hdr.aux as usize;
                let base = ObjectHeader::payload_ptr(obj_hdr).cast::<AtomicPtr<ObjectHeader>>();
                for idx in 0..len {
                    // SAFETY: `idx < len` within the inline reference array.
                    let slot_ptr = unsafe { base.add(idx) };
                    // SAFETY: aligned pointer slot.
                    let child = unsafe { (&*slot_ptr).load(Ordering::Acquire) };
                    check_one(slot_ptr as usize, child, report)?;
                }
            }
            FlatObjectKind::PrimitiveArray { .. } => {}
        }
        Ok(())
    }
}
