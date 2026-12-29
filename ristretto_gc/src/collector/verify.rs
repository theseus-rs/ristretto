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

#[cfg(test)]
#[expect(
    clippy::indexing_slicing,
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "unit test injects targeted bitmap/header faults to verify every invariant check"
)]
mod tests {
    use super::*;
    use crate::arena::{BLOCK_STATE_FULL, BLOCK_STATE_RECYCLABLE};
    use crate::header::{HEADER_SIZE, OLD_BIT, RUST_KIND_BIT, TypeDescriptor};
    use crate::{Configuration, Gc};

    #[test]
    fn verify_heap_catches_every_post_mark_and_post_sweep_invariant_violation() {
        let gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());

        let inst_tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: u32::try_from(HEADER_SIZE + size_of::<*mut ObjectHeader>())
                .expect("size fits u32"),
            ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("offset fits u32")]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 11,
            klass_owner: None,
        });
        let rarr_tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::ReferenceArray,
            instance_size: u32::try_from(HEADER_SIZE).expect("size fits u32"),
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 12,
            klass_owner: None,
        });

        let inst_size = HEADER_SIZE + size_of::<*mut ObjectHeader>();
        let (inst_hdr, inst_slot) = gc
            .alloc_flat_zeroed_rooted(inst_size, inst_tid, 0, 0)
            .expect("inst");
        let (child_hdr, child_slot) = gc
            .alloc_flat_zeroed_rooted(inst_size, inst_tid, 0, 0)
            .expect("child");
        let (rarr_hdr, rarr_slot) = gc
            .alloc_flat_zeroed_rooted(inst_size, rarr_tid, 1, 0)
            .expect("rarr");
        let rust_obj = Gc::new(&gc, 42u32);

        // Point `inst_hdr` and `rarr_hdr[0]` at `child_hdr`.
        // SAFETY: `inst_hdr`, `rarr_hdr`, and `child_hdr` are live rooted objects.
        unsafe {
            let inst_field = inst_hdr
                .cast::<u8>()
                .add(HEADER_SIZE)
                .cast::<AtomicPtr<ObjectHeader>>();
            (&*inst_field).store(child_hdr, Ordering::Release);
            let rarr_elem = ObjectHeader::payload_ptr(rarr_hdr).cast::<AtomicPtr<ObjectHeader>>();
            (&*rarr_elem).store(child_hdr, Ordering::Release);
        }

        // Retire TLABs and verify baseline heap passes.
        gc.collect_full().expect("full gc");
        let base_report = gc.verify_heap().expect("healthy heap");
        assert!(base_report.objects_checked >= 4);

        // Grab the active block holding `inst_hdr`.
        // SAFETY: `inst_hdr` lives inside an active Immix block.
        let blk = unsafe { BlockHeader::from_interior_ptr(inst_hdr.cast::<u8>()) };
        let blk_addr = blk as usize;
        // SAFETY: `blk` is a live active block in `gc`.
        let hdr = unsafe { &*blk };
        let inst_off = (inst_hdr as usize) - blk_addr;
        let child_off = (child_hdr as usize) - blk_addr;
        let rarr_off = (rarr_hdr as usize) - blk_addr;
        let rust_hdr = rust_obj.header_ptr();
        let fake_inactive = std::ptr::without_provenance_mut::<ObjectHeader>(0xDEAD_0000);

        // --- Helper boundary tests ---
        assert!(GarbageCollector::verify_lines_marked(blk_addr, hdr, inst_off, 0).is_ok());
        assert!(GarbageCollector::verify_lines_marked(blk_addr, hdr, BLOCK_SIZE, 16).is_ok());

        // --- Test `check_post_mark_invariants` error branches ---
        let cycle_id = 77u64;
        {
            let mut cycle = lock(&gc.cycle);
            cycle.sweep_blocks = vec![blk];
        }

        // Skip allocating block and cycle mismatch block.
        let orig_state = hdr.state.swap(BLOCK_STATE_ALLOCATING, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_ok()
        );
        hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
        let orig_sweep_id = hdr.sweep_cycle_id.swap(cycle_id - 1, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_ok()
        );
        hdr.sweep_cycle_id.store(cycle_id, Ordering::Release);

        // 1. Lost HEADER_LINES_MASK in prev_line_bitmap[0].
        let orig_prev0 = hdr.prev_line_bitmap[0].swap(0, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        #[cfg(panic = "unwind")]
        {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                gc.verify_heap_post_mark(CollectionKind::Full, cycle_id);
            }));
            assert!(res.is_err());
        }
        hdr.prev_line_bitmap[0].store(orig_prev0, Ordering::Release);

        // 1b. Non-zero page_queued.
        hdr.page_queued.store(1, Ordering::Release);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        hdr.page_queued.store(0, Ordering::Release);

        // 1c. GEN_MIXED Young curr_line_bitmap overlaps old_line_bitmap.
        let orig_gen = hdr.generation.swap(GEN_MIXED, Ordering::AcqRel);
        let orig_curr0 = hdr.curr_line_bitmap[0].swap(1u64 << FIRST_USABLE_LINE, Ordering::AcqRel);
        let orig_old0 = hdr.old_line_bitmap[0].swap(1u64 << FIRST_USABLE_LINE, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Young, cycle_id)
                .is_err()
        );
        hdr.curr_line_bitmap[0].store(orig_curr0, Ordering::Release);
        hdr.old_line_bitmap[0].store(orig_old0, Ordering::Release);
        hdr.generation.store(orig_gen, Ordering::Release);

        // 2. mark_bitmap not subset of obj_start_bitmap.
        let orig_m0 = hdr.mark_bitmap[0].swap(1, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        hdr.mark_bitmap[0].store(orig_m0, Ordering::Release);

        // 2b. Unscanned Green Tea granules.
        let inst_word = (inst_off >> crate::header::GRANULE_SHIFT) / 64;
        let inst_bit = 1u64 << ((inst_off >> crate::header::GRANULE_SHIFT) % 64);
        let orig_mw = hdr.mark_bitmap[inst_word].swap(inst_bit, Ordering::AcqRel);
        let orig_sw = hdr.scanned_bitmap[inst_word].swap(0, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );

        // 3. Out-of-range marked offset (< BLOCK_HEADER_SIZE) where start bit is also set.
        hdr.mark_bitmap[inst_word].store(orig_mw, Ordering::Release);
        hdr.scanned_bitmap[inst_word].store(orig_sw, Ordering::Release);
        let orig_start0 = hdr.obj_start_bitmap[0].swap(1, Ordering::AcqRel);
        let orig_scan0 = hdr.scanned_bitmap[0].swap(1, Ordering::AcqRel);
        hdr.mark_bitmap[0].store(1, Ordering::Release);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        hdr.mark_bitmap[0].store(orig_m0, Ordering::Release);
        hdr.scanned_bitmap[0].store(orig_scan0, Ordering::Release);
        hdr.obj_start_bitmap[0].store(orig_start0, Ordering::Release);

        // 4. Marked object missing line bit in curr_line_bitmap.
        hdr.mark_bitmap[inst_word].store(inst_bit, Ordering::Release);
        hdr.scanned_bitmap[inst_word].store(inst_bit, Ordering::Release);
        let line_word_idx = (inst_off >> LINE_SHIFT) / 64;
        let orig_line_word = hdr.curr_line_bitmap[line_word_idx].swap(0, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        // Mark the lines properly so we reach verify_flat_edges_live.
        hdr.mark_lines(inst_off, inst_size);

        // 5. verify_flat_edges_live: instance pointing to unmarked child, then inactive header.
        let child_word = (child_off >> crate::header::GRANULE_SHIFT) / 64;
        let child_bit = 1u64 << ((child_off >> crate::header::GRANULE_SHIFT) % 64);
        let orig_child_m = hdr.mark_bitmap[child_word].fetch_and(!child_bit, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        // SAFETY: temporarily store inactive pointer in `inst_hdr` field and restore immediately.
        unsafe {
            let inst_field = inst_hdr
                .cast::<u8>()
                .add(HEADER_SIZE)
                .cast::<AtomicPtr<ObjectHeader>>();
            (&*inst_field).store(fake_inactive, Ordering::Release);
            assert!(
                gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                    .is_err()
            );
            (&*inst_field).store(child_hdr, Ordering::Release);
        }
        hdr.mark_bitmap[child_word].store(orig_child_m, Ordering::Release);
        hdr.mark_bitmap[inst_word].store(orig_mw, Ordering::Release);
        hdr.scanned_bitmap[inst_word].store(orig_sw, Ordering::Release);
        hdr.curr_line_bitmap[line_word_idx].store(orig_line_word, Ordering::Release);

        // 6. verify_flat_edges_live on ReferenceArray: unmarked elem, then inactive elem, then unknown type_id.
        let rarr_word = (rarr_off >> crate::header::GRANULE_SHIFT) / 64;
        let rarr_bit = 1u64 << ((rarr_off >> crate::header::GRANULE_SHIFT) % 64);
        let orig_rarr_m = hdr.mark_bitmap[rarr_word].swap(rarr_bit, Ordering::AcqRel);
        let orig_rarr_s = hdr.scanned_bitmap[rarr_word].swap(rarr_bit, Ordering::AcqRel);
        let rarr_lw = (rarr_off >> LINE_SHIFT) / 64;
        let orig_rarr_lw = hdr.curr_line_bitmap[rarr_lw].load(Ordering::Acquire);
        hdr.mark_lines(rarr_off, inst_size);
        let orig_cm2 = hdr.mark_bitmap[child_word].fetch_and(!child_bit, Ordering::AcqRel);
        assert!(
            gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                .is_err()
        );
        // SAFETY: temporarily point ref array elem at inactive header and restore.
        unsafe {
            let rarr_elem = ObjectHeader::payload_ptr(rarr_hdr).cast::<AtomicPtr<ObjectHeader>>();
            (&*rarr_elem).store(fake_inactive, Ordering::Release);
            assert!(
                gc.check_post_mark_invariants(CollectionKind::Full, cycle_id)
                    .is_err()
            );
            (&*rarr_elem).store(child_hdr, Ordering::Release);
        }
        hdr.mark_bitmap[child_word].store(orig_cm2, Ordering::Release);
        hdr.mark_bitmap[rarr_word].store(orig_rarr_m, Ordering::Release);
        hdr.scanned_bitmap[rarr_word].store(orig_rarr_s, Ordering::Release);
        hdr.curr_line_bitmap[rarr_lw].store(orig_rarr_lw, Ordering::Release);

        // Restore sweep_blocks & block state/sweep_cycle_id.
        hdr.state.store(orig_state, Ordering::Release);
        hdr.sweep_cycle_id.store(orig_sweep_id, Ordering::Release);
        lock(&gc.cycle).sweep_blocks.clear();

        // --- Test `verify_heap_inner` error branches ---
        // A. Missing HEADER_LINES_MASK + verify_heap_post_sweep panic wrapper.
        let orig_p0 = hdr.prev_line_bitmap[0].swap(0, Ordering::AcqRel);
        assert!(gc.verify_heap().is_err());
        #[cfg(panic = "unwind")]
        {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                gc.verify_heap_post_sweep(CollectionKind::Full, 1);
            }));
            assert!(res.is_err());
        }
        hdr.prev_line_bitmap[0].store(orig_p0, Ordering::Release);

        // B. Non-zero GEN_MIXED metadata in non-mixed block.
        let prev_gen = hdr.generation.swap(GEN_YOUNG, Ordering::AcqRel);
        hdr.old_live_objects.store(1, Ordering::Release);
        assert!(gc.verify_heap().is_err());
        hdr.old_live_objects.store(0, Ordering::Release);

        // C. Invalid object start offset (< BLOCK_HEADER_SIZE).
        let orig_s0 = hdr.obj_start_bitmap[0].swap(1, Ordering::AcqRel);
        assert!(gc.verify_heap().is_err());
        hdr.obj_start_bitmap[0].store(orig_s0, Ordering::Release);

        // D. Generation mismatches: OLD obj in GEN_YOUNG block, YOUNG obj in GEN_OLD block, GEN_MIXED line-segregation & old_live_objects mismatch.
        // SAFETY: `inst_hdr` is a live object inside `blk`.
        let orig_inst_mw = unsafe { (&*inst_hdr).mark_word.load(Ordering::Acquire) };
        // SAFETY: temporarily toggle `OLD_BIT` and restore.
        unsafe {
            (&*inst_hdr)
                .mark_word
                .store(orig_inst_mw | OLD_BIT, Ordering::Release);
            assert!(gc.verify_heap().is_err());

            hdr.generation.store(GEN_OLD, Ordering::Release);
            (&*inst_hdr)
                .mark_word
                .store(orig_inst_mw & !OLD_BIT, Ordering::Release);
            assert!(gc.verify_heap().is_err());

            hdr.generation.store(GEN_MIXED, Ordering::Release);
            // `inst_hdr` is young, mark its line as old -> line-segregation violation.
            let line_idx = inst_off >> LINE_SHIFT;
            let lw = line_idx / 64;
            let lb = 1u64 << (line_idx % 64);
            let orig_ol = hdr.old_line_bitmap[lw].swap(lb, Ordering::AcqRel);
            assert!(gc.verify_heap().is_err());
            hdr.old_line_bitmap[lw].store(orig_ol, Ordering::Release);

            // `old_live_objects` mismatch on GEN_MIXED block.
            hdr.old_live_objects.store(99, Ordering::Release);
            assert!(gc.verify_heap().is_err());
            hdr.old_live_objects.store(0, Ordering::Release);

            (&*inst_hdr)
                .mark_word
                .store(orig_inst_mw, Ordering::Release);
        }
        hdr.generation.store(prev_gen, Ordering::Release);

        // E. object_count mismatch on non-allocating block.
        let prev_st = hdr.state.swap(BLOCK_STATE_RECYCLABLE, Ordering::AcqRel);
        let prev_oc = hdr.object_count.swap(9999, Ordering::AcqRel);
        assert!(gc.verify_heap().is_err());
        hdr.object_count.store(prev_oc, Ordering::Release);
        hdr.state.store(prev_st, Ordering::Release);

        // F. Global live_objects and managed_bytes mismatch.
        let prev_live = gc.live_objects.swap(999_999, Ordering::AcqRel);
        assert!(gc.verify_heap().is_err());
        gc.live_objects.store(prev_live, Ordering::Release);
        let prev_bytes = gc.managed_bytes.swap(999_999_999, Ordering::AcqRel);
        assert!(gc.verify_heap().is_err());
        gc.managed_bytes.store(prev_bytes, Ordering::Release);

        // G. verified_object_size: unknown rust type_id & unknown flat type_id; verify_flat_edges_* unknown type_id.
        // SAFETY: temporarily corrupt `type_id` on live headers and restore immediately.
        unsafe {
            let orig_rust_tid = (*rust_hdr).type_id;
            (*rust_hdr).type_id = u32::MAX - 5;
            assert!(gc.verified_object_size(rust_hdr).is_err());
            (*rust_hdr).type_id = orig_rust_tid;

            let orig_flat_tid = (*inst_hdr).type_id;
            (*inst_hdr).type_id = u32::MAX - 5;
            assert!(gc.verified_object_size(inst_hdr).is_err());
            assert!(
                gc.verify_flat_edges_live(inst_hdr, CollectionKind::Full, 1)
                    .is_ok()
            );
            let mut dummy_report = HeapVerificationReport::default();
            assert!(
                gc.verify_flat_edges_structural(inst_hdr, false, false, &mut dummy_report)
                    .is_ok()
            );
            (*inst_hdr).type_id = orig_flat_tid;

            // verify_flat_edges_structural inactive child pointer error.
            let inst_field = inst_hdr
                .cast::<u8>()
                .add(HEADER_SIZE)
                .cast::<AtomicPtr<ObjectHeader>>();
            (&*inst_field).store(fake_inactive, Ordering::Release);
            assert!(
                gc.verify_flat_edges_structural(inst_hdr, false, false, &mut dummy_report)
                    .is_err()
            );
            (&*inst_field).store(child_hdr, Ordering::Release);

            // Also confirm RUST_KIND_BIT check works cleanly.
            assert_ne!(
                (*rust_hdr).mark_word.load(Ordering::Relaxed) & RUST_KIND_BIT,
                0
            );
        }

        // Everything restored -> heap verifies cleanly again!
        assert!(gc.verify_heap().is_ok());
        drop(rust_obj);
        gc.unroot_flat_header(rarr_slot, rarr_hdr);
        gc.unroot_flat_header(child_slot, child_hdr);
        gc.unroot_flat_header(inst_slot, inst_hdr);
    }

    #[test]
    fn verify_heap_and_after_marking_clean_across_immix_los_and_generations() {
        #[repr(align(64))]
        struct AlignedExt([u64; 8]);
        // SAFETY: `AlignedExt` contains no GC pointers.
        unsafe impl crate::Trace for AlignedExt {
            fn trace(&self, _collector: &GarbageCollector) {}
        }

        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .threads(0)
                .promotion_age(1)
                .verify_heap(true)
                .build(),
        );
        let inst_tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: u32::try_from(HEADER_SIZE + 8).expect("u32"),
            ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32")]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 201,
            klass_owner: None,
        });
        let rarr_tid = gc.types().register(TypeDescriptor {
            kind: FlatObjectKind::ReferenceArray,
            instance_size: 0,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 202,
            klass_owner: None,
        });

        // Immix instance + child + small ref array + Arena LOS ref array + External LOS Rust object.
        let (parent_hdr, parent_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 8, inst_tid, 0, 0)
            .expect("parent");
        let (child_hdr, child_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 8, inst_tid, 0, 0)
            .expect("child");
        let (rarr_hdr, rarr_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 32, rarr_tid, 4, 0)
            .expect("small rarr");
        let los_elems = 3072u32;
        let los_size = HEADER_SIZE + (los_elems as usize) * 8;
        let (los_hdr, los_slot) = gc
            .alloc_flat_zeroed_rooted(los_size, rarr_tid, los_elems, 0)
            .expect("arena los rarr");
        let ext_obj = Gc::with_collector(&gc, AlignedExt([1; 8]));

        // Wire edges + promote parent & LOS via Young GCs, then add fresh young child with write barrier.
        // SAFETY: all headers are live and rooted above.
        unsafe {
            let p_slot = parent_hdr
                .cast::<u8>()
                .add(HEADER_SIZE)
                .cast::<AtomicPtr<ObjectHeader>>();
            (&*p_slot).store(child_hdr, Ordering::Release);
            gc.write_barrier_ref(
                crate::HeapRef(parent_hdr),
                (parent_hdr as usize) + HEADER_SIZE,
                crate::HeapRef::NULL,
            );
            let r_base = ObjectHeader::payload_ptr(rarr_hdr).cast::<AtomicPtr<ObjectHeader>>();
            (&*r_base).store(child_hdr, Ordering::Release);
            gc.write_barrier_ref(
                crate::HeapRef(rarr_hdr),
                (rarr_hdr as usize) + HEADER_SIZE,
                crate::HeapRef::NULL,
            );
            let l_base = ObjectHeader::payload_ptr(los_hdr).cast::<AtomicPtr<ObjectHeader>>();
            (&*l_base).store(child_hdr, Ordering::Release);
            gc.write_barrier_ref(
                crate::HeapRef(los_hdr),
                (los_hdr as usize) + HEADER_SIZE,
                crate::HeapRef::NULL,
            );
        }

        // Run Young GCs to promote to OLD, then attach a fresh YOUNG child to exercise old->young card verification.
        for _ in 0..3 {
            gc.collect_young();
            while !gc.step() {}
        }
        let (young_hdr, young_slot) = gc
            .alloc_flat_zeroed_rooted(HEADER_SIZE + 8, inst_tid, 0, 0)
            .expect("young");
        // SAFETY: `parent_hdr`, `los_hdr`, `young_hdr` are live rooted headers.
        unsafe {
            let p_slot = parent_hdr
                .cast::<u8>()
                .add(HEADER_SIZE)
                .cast::<AtomicPtr<ObjectHeader>>();
            (&*p_slot).store(young_hdr, Ordering::Release);
            gc.write_barrier_ref(
                crate::HeapRef(parent_hdr),
                (parent_hdr as usize) + HEADER_SIZE,
                crate::HeapRef(child_hdr),
            );
            let l_base = ObjectHeader::payload_ptr(los_hdr).cast::<AtomicPtr<ObjectHeader>>();
            (&*l_base).store(young_hdr, Ordering::Release);
            gc.write_barrier_ref(
                crate::HeapRef(los_hdr),
                (los_hdr as usize) + HEADER_SIZE,
                crate::HeapRef(child_hdr),
            );
        }
        let report = gc.verify_heap().expect("clean verify_heap");
        assert!(report.blocks_checked > 0);
        assert!(report.los_checked >= 2);
        assert!(report.old_to_young_edges_checked >= 1);

        // Full GC with verify_heap(true) exercises `verify_after_marking` + `verify_flat_edges_live`.
        gc.collect_full().expect("full gc with verify");
        let _ = ext_obj;
        gc.unroot_flat_header(young_slot, young_hdr);
        gc.unroot_flat_header(los_slot, los_hdr);
        gc.unroot_flat_header(rarr_slot, rarr_hdr);
        gc.unroot_flat_header(child_slot, child_hdr);
        gc.unroot_flat_header(parent_slot, parent_hdr);
    }
}
