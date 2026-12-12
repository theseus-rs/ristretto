//! Integration tests for P2C fine-grained incremental tracing:
//! - Parallel & O(1)-bounded `CycleStage::Preparing` bitmap clearing (> 32 blocks)
//! - Parallel & bounded Lane 2 dirty-card scanning (`DirtyImmixCard` / `DirtyLosCard`)
//! - Multi-worker parallel card & large-array slice work stealing with `verify_heap(true)`
#![allow(unsafe_code)]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert incremental tracing invariants directly"
)]

#[cfg(not(target_family = "wasm"))]
use ristretto_gc::Gc;
use ristretto_gc::{
    Configuration, FlatObjectKind, GarbageCollector, HeapRef, ObjectHeader, Result, TypeDescriptor,
};
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicPtr, Ordering};
#[cfg(not(target_family = "wasm"))]
use std::thread;

fn write_ref_slot(gc: &GarbageCollector, owner: *mut ObjectHeader, byte_off: usize, val: HeapRef) {
    // SAFETY: `owner` is a live flat object and `byte_off` is a validated 8-byte-aligned ref slot.
    unsafe {
        let slot = owner
            .cast::<u8>()
            .add(byte_off)
            .cast::<AtomicPtr<ObjectHeader>>();
        let old = (*slot).swap(val.0, Ordering::AcqRel);
        gc.write_barrier_ref(HeapRef(owner), slot as usize, HeapRef(old));
    }
}

fn read_ref_slot(owner: *mut ObjectHeader, byte_off: usize) -> *mut ObjectHeader {
    // SAFETY: `owner` is a live flat object and `byte_off` is a validated 8-byte-aligned ref slot.
    unsafe {
        let slot = owner
            .cast::<u8>()
            .add(byte_off)
            .cast::<AtomicPtr<ObjectHeader>>();
        (*slot).load(Ordering::Acquire)
    }
}

#[test]
fn large_heap_preparing_and_marking_advance_in_bounded_incremental_steps() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .incremental_step_size(16)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let leaf_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 32,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 401,
        klass_owner: None,
    });
    // 2 KiB objects -> ~30 per 64 KiB block; 1,600 objects spans > 50 blocks (> PREP_BATCH_SIZE=32).
    let big_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 2048,
        ref_offsets: Box::new([16]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 402,
        klass_owner: None,
    });

    let mut roots = Vec::with_capacity(1600);
    for idx in 0..1600u32 {
        let leaf = gc.alloc_flat_zeroed(32, leaf_tid, idx + 1, 0)?;
        let (holder, slot) = gc.alloc_flat_zeroed_rooted(2048, big_tid, 0, 0)?;
        write_ref_slot(&gc, holder, 16, leaf);
        roots.push((holder, slot));
    }

    // Trigger Full GC and drive cooperatively one `step()` at a time (Wasm model).
    gc.collect();
    let mut steps = 0usize;
    while !gc.step() {
        steps += 1;
        assert!(steps < 50_000, "incremental cycle did not terminate");
    }
    assert!(
        steps >= 10,
        "expected bounded multi-step incremental cycle across > 50 blocks, got only {steps} steps"
    );

    for (idx, &(holder, _)) in roots.iter().enumerate() {
        let child = read_ref_slot(holder, 16);
        assert!(!child.is_null());
        // SAFETY: `child` is retained by rooted `holder`.
        let aux = unsafe { (&*child).aux };
        assert_eq!(aux, u32::try_from(idx + 1).unwrap_or(u32::MAX));
    }
    gc.verify_heap()?;
    for (holder, slot) in roots {
        gc.unroot_flat_header(slot, holder);
    }
    Ok(())
}

#[test]
fn dirty_old_cards_scan_incrementally_via_lane2_without_losing_young_targets() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .promotion_age(1)
            .incremental_step_size(16)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let holder_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 512,
        ref_offsets: Box::new([16]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 403,
        klass_owner: None,
    });
    let leaf_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 32,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 404,
        klass_owner: None,
    });

    // Allocate 320 512-byte holders (one per 512 B card -> ~320 distinct cards) and promote them.
    let mut holders = Vec::with_capacity(320);
    for i in 0..320u32 {
        holders.push(gc.alloc_flat_zeroed_rooted(512, holder_tid, i, 0)?);
    }
    gc.collect_young();
    while !gc.step() {}
    for &(h, _) in &holders {
        // SAFETY: `h` is rooted.
        assert!(unsafe { (&*h).is_old() }, "holder must be promoted");
    }

    // Mutate all 320 old holders to point to freshly allocated unrooted young leaves,
    // dirtying ~320 distinct old cards!
    for (idx, &(h, _)) in holders.iter().enumerate() {
        let young_leaf =
            gc.alloc_flat_zeroed(32, leaf_tid, u32::try_from(idx + 1).unwrap_or(0), 0)?;
        write_ref_slot(&gc, h, 16, young_leaf);
    }

    // Drive Young GC incrementally with small `incremental_step_size = 16`: dirty cards
    // must be scanned incrementally in Marking (many bounded steps) rather than all in RootScan!
    gc.collect_young();
    let mut steps = 0usize;
    while !gc.step() {
        steps += 1;
        assert!(steps < 50_000, "incremental dirty-card Young GC stalled");
    }
    assert!(
        steps >= 20,
        "expected >= 20 bounded steps to scan ~320 dirty cards at step_size=16, got {steps}"
    );

    for (idx, &(h, _)) in holders.iter().enumerate() {
        let child = read_ref_slot(h, 16);
        assert!(!child.is_null(), "young leaf at index {idx} was lost");
        // SAFETY: `child` must have been retained by Lane 2 dirty-card scanning.
        let aux = unsafe { (&*child).aux };
        assert_eq!(aux, u32::try_from(idx + 1).unwrap_or(0));
    }
    gc.verify_heap()?;
    for (h, slot) in holders {
        gc.unroot_flat_header(slot, h);
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn parallel_preparing_dirty_cards_and_large_ref_array_slicing_under_four_workers() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(4)
            .promotion_age(2)
            .allocation_threshold(512 * 1024)
            .verify_heap(true)
            .build(),
    );
    gc.start();

    let ref_arr_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::ReferenceArray,
        instance_size: 16,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 405,
        klass_owner: None,
    });
    let leaf_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 32,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 406,
        klass_owner: None,
    });
    let churn_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 512,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 407,
        klass_owner: None,
    });

    // Allocate an 8,192-element LOS ReferenceArray (~64 KiB + header = 2 blocks, 128+ cards)
    // and promote it into GEN_OLD, alongside a rooted Rust Gc<Vec<Gc<u64>>>.
    let arr_len = 8192usize;
    let arr_bytes = 16 + arr_len * size_of::<HeapRef>();
    let (arr, arr_slot) = gc.alloc_flat_zeroed_rooted(
        arr_bytes,
        ref_arr_tid,
        u32::try_from(arr_len).unwrap_or(u32::MAX),
        0,
    )?;
    let mut rust_elems = Vec::with_capacity(64);
    for v in 0..64u64 {
        rust_elems.push(Gc::with_collector(&gc, v).into_rooted());
    }
    let rust_vec = Gc::with_collector(&gc, rust_elems);

    // Promote arr into GEN_OLD across Young/Full cycles.
    for _ in 0..3 {
        gc.collect_young();
        while !gc.step() {}
    }

    // Populate all 8,192 slots with fresh young objects (dirtying every card in the LOS span)
    // while a background mutator concurrently churns > 40 blocks of garbage.
    let stop = Arc::new(AtomicBool::new(false));
    let mutator_gc = gc.clone();
    let mutator_stop = stop.clone();
    let mutator = thread::spawn(move || {
        let mut i = 0u32;
        while !mutator_stop.load(Ordering::Relaxed) {
            let _ = mutator_gc.alloc_flat_zeroed(512, churn_tid, i, 0);
            i = i.wrapping_add(1);
            if i.is_multiple_of(128) {
                thread::yield_now();
            }
        }
    });

    for idx in 0..arr_len {
        let leaf = gc.alloc_flat_zeroed(32, leaf_tid, u32::try_from(idx + 1).unwrap_or(0), 0)?;
        write_ref_slot(&gc, arr, 16 + idx * size_of::<HeapRef>(), leaf);
    }

    // Run both Young GC (parallel DirtyLosCard + DirtyImmixCard scanning) and Full GC
    // (parallel Preparing + parallel RefArraySlice work stealing) while the mutator churns.
    let before_cycles = gc.statistics()?.collections_completed;
    gc.collect_young();
    while gc.statistics()?.collections_completed <= before_cycles {
        thread::yield_now();
    }
    gc.collect_full()?;

    stop.store(true, Ordering::Relaxed);
    assert!(mutator.join().is_ok(), "mutator thread panicked");
    // A collection requested by the mutator can still be sweeping. Join the GC
    // workers before comparing exact heap counters with the object-start bitmaps.
    gc.stop()?;

    for idx in 0..arr_len {
        let child = read_ref_slot(arr, 16 + idx * size_of::<HeapRef>());
        assert!(!child.is_null(), "slot {idx} was lost");
        // SAFETY: `child` is live.
        let aux = unsafe { (&*child).aux };
        assert_eq!(aux, u32::try_from(idx + 1).unwrap_or(0));
    }
    assert_eq!(rust_vec.len(), 64);

    gc.verify_heap()?;
    gc.unroot_flat_header(arr_slot, arr);
    drop(rust_vec);
    Ok(())
}
