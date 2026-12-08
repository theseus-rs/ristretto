//! Phase 2A integration tests for G1/V8 generational heuristics:
//! dynamic tenuring age, IHOP old-gen occupancy triggering, leaf pretenuring into
//! `old_recyclable_blocks` and Arena LOS, and O(1) leaf-block card-scan skipping.
#![cfg(not(target_family = "wasm"))]
#![allow(unsafe_code)]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert GC heuristic invariants directly"
)]

use ristretto_gc::arena::GEN_OLD;
use ristretto_gc::{
    Configuration, FlatObjectKind, GarbageCollector, Result, TYPE_ID_BYTE_ARRAY, TypeDescriptor,
};
use std::sync::atomic::Ordering;

fn register_leaf_type(gc: &GarbageCollector) -> u32 {
    // 256-byte (1-line) reference-free leaf instance.
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 256,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 301,
        klass_owner: None,
    })
}

fn register_ref_type(gc: &GarbageCollector) -> u32 {
    // 256-byte (1-line) pointer-bearing instance.
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 256,
        ref_offsets: Box::new([16]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 302,
        klass_owner: None,
    })
}

fn run_young(gc: &GarbageCollector) {
    gc.collect_young();
    while !gc.step() {}
}

#[test]
fn leaf_pretenuring_allocates_directly_into_old_recyclable_blocks_and_los() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .promotion_age(1)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let leaf_tid = register_leaf_type(&gc);
    assert!(!gc.types().is_leaf_pretenured(leaf_tid));

    // Fill 1 full block (248 leaf instances) and promote to GEN_OLD (`>= 128` promotions!).
    let mut roots = Vec::with_capacity(248);
    for _ in 0..248 {
        roots.push(gc.alloc_flat_zeroed_rooted(256, leaf_tid, 0, 0)?);
    }
    run_young(&gc);
    run_young(&gc);

    // Drop only 25 objects (~10% old mortality <= 25%) leaving 223 live lines:
    // `200 < 223 <= 232` -> Full GC pushes block into `old_recyclable_blocks` AND marks
    // `leaf_tid` pretenured!
    for (hdr, root) in roots.drain(223..) {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    gc.verify_heap()?;

    assert!(
        gc.types().is_leaf_pretenured(leaf_tid),
        "expected leaf_tid to become pretenured after >= 128 low-mortality promotions"
    );

    // Newly allocated leaf objects MUST allocate directly into `old_recyclable_blocks` with OLD_BIT!
    let mut pretenured_roots = Vec::new();
    for _ in 0..10 {
        let (hdr, root) = gc.alloc_flat_zeroed_rooted(256, leaf_tid, 0, 0)?;
        assert!(
            // SAFETY: `hdr` is rooted.
            unsafe { (&*hdr).is_old() },
            "expected pretenured leaf Immix object to be born directly with OLD_BIT"
        );
        pretenured_roots.push((hdr, root));
    }

    // Also promote 140 byte arrays to trigger leaf pretenuring on `TYPE_ID_BYTE_ARRAY`, then
    // verify a large 32 KiB Arena LOS byte[] is born directly into GEN_OLD!
    let mut byte_roots = Vec::new();
    for _ in 0..140 {
        byte_roots.push(gc.alloc_flat_zeroed_rooted(64, TYPE_ID_BYTE_ARRAY, 48, 0)?);
    }
    run_young(&gc);
    run_young(&gc);
    gc.collect_full()?;
    assert!(gc.types().is_leaf_pretenured(TYPE_ID_BYTE_ARRAY));

    let (los_hdr, los_root) =
        gc.alloc_flat_zeroed_rooted(32 * 1024, TYPE_ID_BYTE_ARRAY, 32 * 1024 - 16, 0)?;
    assert!(
        // SAFETY: `los_hdr` is rooted.
        unsafe { (&*los_hdr).is_old() },
        "expected pretenured leaf Arena LOS byte[] to be born directly in GEN_OLD"
    );
    gc.verify_heap()?;

    // Verify leaf GEN_OLD blocks have `has_ref_objects == false` (O(1) dirty-card skip!).
    let leaf_old_skipped = gc.arena().snapshot_active_blocks().into_iter().any(|blk| {
        // SAFETY: active arena block while quiescent.
        unsafe {
            let h = &*blk;
            h.generation.load(Ordering::Acquire) == GEN_OLD
                && !h.has_ref_objects.load(Ordering::Acquire)
        }
    });
    assert!(
        leaf_old_skipped,
        "expected pure-leaf GEN_OLD block with has_ref_objects == false"
    );

    // Tear down cleanly.
    gc.unroot_flat_header(los_root, los_hdr);
    for (hdr, root) in pretenured_roots {
        gc.unroot_flat_header(root, hdr);
    }
    for (hdr, root) in byte_roots {
        gc.unroot_flat_header(root, hdr);
    }
    for (hdr, root) in roots {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    gc.verify_heap()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn pointer_bearing_old_blocks_mark_has_ref_objects_true() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .promotion_age(1)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let ref_tid = register_ref_type(&gc);

    // Fill 1 dense block of pointer-bearing objects and promote to GEN_OLD.
    let mut roots = Vec::with_capacity(248);
    for _ in 0..248 {
        roots.push(gc.alloc_flat_zeroed_rooted(256, ref_tid, 0, 0)?);
    }
    run_young(&gc);
    run_young(&gc);
    gc.verify_heap()?;

    let ref_old_marked = gc.arena().snapshot_active_blocks().into_iter().any(|blk| {
        // SAFETY: active arena block while quiescent.
        unsafe {
            let h = &*blk;
            h.generation.load(Ordering::Acquire) == GEN_OLD
                && h.has_ref_objects.load(Ordering::Acquire)
        }
    });
    assert!(
        ref_old_marked,
        "expected pointer-bearing GEN_OLD block to set has_ref_objects == true"
    );

    for (hdr, root) in roots {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn adaptive_tenuring_raises_promotion_age_on_high_old_mortality() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .adaptive_tenuring(true)
            .build(),
    );
    assert_eq!(gc.effective_promotion_age(), 2);
    let leaf_tid = register_leaf_type(&gc);

    // Repeatedly promote 2 blocks of medium-lived objects into GEN_OLD, then drop 80% of them
    // before Full GC so old-gen mortality exceeds 35%.
    for _ in 0..3 {
        let mut batch = Vec::with_capacity(512);
        for _ in 0..512 {
            batch.push(gc.alloc_flat_zeroed_rooted(256, leaf_tid, 0, 0)?);
        }
        let age_needed = gc.effective_promotion_age();
        for _ in 0..=age_needed {
            run_young(&gc);
        }
        for (hdr, root) in batch {
            gc.unroot_flat_header(root, hdr);
        }
        gc.collect_full()?;
    }

    assert!(
        gc.effective_promotion_age() > 2,
        "expected adaptive tenuring age > 2 after repeated high old-gen mortality, got {}",
        gc.effective_promotion_age()
    );
    Ok(())
}

#[test]
fn ihop_triggers_full_gc_when_old_gen_crosses_threshold() -> Result<()> {
    let limit = 4 * 1024 * 1024;
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(limit)
            .promotion_age(1)
            .allocation_threshold(2 * 1024 * 1024)
            .build(),
    );
    let leaf_tid = register_leaf_type(&gc);

    // Promote > 2 MiB of live objects into old generation (> 45% IHOP of 4 MiB heap!).
    let mut roots = Vec::new();
    for _ in 0..250 {
        roots.push(gc.alloc_flat_zeroed_rooted(8 * 1024, TYPE_ID_BYTE_ARRAY, 8100, 0)?);
    }
    // Allocate a few small objects and run young cycles to promote & trigger IHOP.
    let (extra, extra_root) = gc.alloc_flat_zeroed_rooted(256, leaf_tid, 0, 0)?;
    run_young(&gc);
    run_young(&gc);
    // Drain any IHOP-scheduled follow-up Full GC!
    while !gc.step() {}

    assert!(
        gc.old_gen_bytes() > 0 && gc.ihop_threshold_bytes() > 0,
        "expected tracked old_gen_bytes ({}) and ihop_threshold_bytes ({})",
        gc.old_gen_bytes(),
        gc.ihop_threshold_bytes()
    );
    assert!(
        gc.statistics()?.full_collections >= 1,
        "expected IHOP to trigger at least one Full GC once old_gen_bytes exceeded threshold"
    );

    gc.unroot_flat_header(extra_root, extra);
    for (hdr, root) in roots {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}
