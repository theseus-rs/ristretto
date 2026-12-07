//! Phase 1D tests for line-segregated `GEN_MIXED` old-generation space reuse
//! and the `old_recyclable_blocks` pretenuring pool.
#![cfg(not(target_family = "wasm"))]
#![allow(unsafe_code)]
#![expect(
    clippy::panic_in_result_fn,
    clippy::unwrap_in_result,
    reason = "integration tests assert GC invariants directly"
)]

use ristretto_gc::arena::{GEN_MIXED, GEN_OLD};
use ristretto_gc::{
    Configuration, FlatObjectKind, GarbageCollector, Gc, HeapRef, ObjectHeader, Result, Trace,
    TypeDescriptor,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::thread;

fn register_line_node_type(gc: &GarbageCollector) -> u32 {
    // 256-byte instance = exactly 1 Immix line, with a single reference field at offset +16.
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 256,
        ref_offsets: Box::new([16]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 101,
        klass_owner: None,
    })
}

fn register_small_node_type(gc: &GarbageCollector) -> u32 {
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 32,
        ref_offsets: Box::new([16]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 102,
        klass_owner: None,
    })
}

fn store_ref_with_barrier(
    gc: &GarbageCollector,
    owner: *mut ObjectHeader,
    field_offset: usize,
    new_child: *mut ObjectHeader,
) {
    // SAFETY: `owner + field_offset` is a validated aligned reference slot in a live flat instance.
    unsafe {
        let slot = &*owner
            .cast::<u8>()
            .add(field_offset)
            .cast::<AtomicPtr<ObjectHeader>>();
        let old = slot.load(Ordering::Acquire);
        gc.write_barrier_ref(
            HeapRef(owner),
            (owner as usize) + field_offset,
            HeapRef(old),
        );
        slot.store(new_child, Ordering::Release);
        // Mark card AFTER the store so concurrent Young GC card clearing cannot miss `new_child`.
        gc.write_barrier_ref(
            HeapRef(owner),
            (owner as usize) + field_offset,
            HeapRef::NULL,
        );
    }
}

fn load_ref(owner: *mut ObjectHeader, field_offset: usize) -> *mut ObjectHeader {
    // SAFETY: `owner + field_offset` is a validated aligned reference slot.
    unsafe {
        (&*owner
            .cast::<u8>()
            .add(field_offset)
            .cast::<AtomicPtr<ObjectHeader>>())
            .load(Ordering::Acquire)
    }
}

fn run_young(gc: &GarbageCollector) {
    gc.collect_young();
    while !gc.step() {}
}

#[test]
fn sparse_old_blocks_transition_to_gen_mixed_and_recycle_free_lines() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .promotion_age(1)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let line_tid = register_line_node_type(&gc);
    let small_tid = register_small_node_type(&gc);

    // Fill ~12 full 64 KiB Immix blocks with 256-byte (1-line) objects (248 usable lines/block).
    let total_initial = 248 * 12;
    let mut roots = Vec::with_capacity(total_initial);
    for _ in 0..total_initial {
        roots.push(gc.alloc_flat_zeroed_rooted(256, line_tid, 0, 0)?);
    }

    // Promote every block into GEN_OLD (`promotion_age = 1`, 100% survival -> dense GEN_OLD).
    run_young(&gc);
    run_young(&gc);
    let blocks_before = gc.arena().snapshot_active_blocks();
    let old_blocks_before = blocks_before
        .iter()
        .filter(|&&blk| {
            // SAFETY: `blk` was snapshotted from active arena blocks while quiescent.
            unsafe { (&*blk).generation.load(Ordering::Acquire) == GEN_OLD }
        })
        .count();
    assert!(
        old_blocks_before >= 10,
        "expected >= 10 dense GEN_OLD blocks before sparsifying, got {old_blocks_before}"
    );

    // Drop 80% of the objects (retain every 5th object so EVERY block keeps ~50/248 live lines,
    // yielding 0 completely empty blocks and ~80% fragmented free space per old block).
    let mut kept_old = Vec::new();
    for (idx, (hdr, root)) in roots.into_iter().enumerate() {
        if idx % 5 == 0 {
            // SAFETY: `hdr` is rooted in `roots`.
            assert!(unsafe { (&*hdr).is_old() });
            kept_old.push((hdr, root));
        } else {
            gc.unroot_flat_header(root, hdr);
        }
    }

    // Full GC sweeps the 80% dead old objects and converts sparse old blocks to `GEN_MIXED`!
    gc.collect_full()?;
    gc.verify_heap()?;

    let committed_after_full = gc.arena().committed_blocks();
    let mixed_blocks = gc
        .arena()
        .snapshot_active_blocks()
        .into_iter()
        .filter(|&blk| {
            // SAFETY: `blk` was snapshotted from active arena blocks while quiescent.
            unsafe { (&*blk).generation.load(Ordering::Acquire) == GEN_MIXED }
        })
        .count();
    assert!(
        mixed_blocks >= 10,
        "expected >= 10 sparse old blocks to transition to GEN_MIXED after Full GC, got {mixed_blocks}"
    );

    // Allocate thousands of young objects (several hundred KiB) across repeated Young GCs,
    // attaching some young objects onto pinned old parents inside the `GEN_MIXED` blocks!
    let mut attached_young = Vec::new();
    for round in 0..6 {
        let mut temp_roots = Vec::new();
        // Allocate ~400 KiB (~6+ blocks worth) of young objects per round into the recycled holes.
        for i in 0..1600 {
            let (young_hdr, young_root) = gc.alloc_flat_zeroed_rooted(256, line_tid, 0, 0)?;
            if i < 32 && round == 0 {
                let &(old_parent, _) = kept_old.get(i * 4).expect("old parent");
                store_ref_with_barrier(&gc, old_parent, 16, young_hdr);
                attached_young.push((old_parent, young_hdr));
                // Unroot `young_hdr` so it is ONLY reachable via the old->young card in GEN_MIXED!
                gc.unroot_flat_header(young_root, young_hdr);
            } else if i % 4 == 0 {
                let (small_hdr, small_root) = gc.alloc_flat_zeroed_rooted(32, small_tid, 0, 0)?;
                store_ref_with_barrier(&gc, young_hdr, 16, small_hdr);
                gc.unroot_flat_header(small_root, small_hdr);
                temp_roots.push((young_hdr, young_root));
            } else {
                gc.unroot_flat_header(young_root, young_hdr);
            }
        }
        // Drop temp roots before sweeping so young holes inside `GEN_MIXED` blocks recycle cleanly.
        for (hdr, root) in temp_roots {
            gc.unroot_flat_header(root, hdr);
        }
        run_young(&gc);
        gc.verify_heap()?;

        // Every young child attached to an old parent in a `GEN_MIXED` block must remain live!
        for &(old_parent, expected_child) in &attached_young {
            assert_eq!(load_ref(old_parent, 16), expected_child);
            assert!(gc.arena().is_active_header(expected_child));
        }
    }

    // Because `GEN_MIXED` recycled the ~80% free holes across all 12 blocks (~600 KiB of holes),
    // committed block count must NOT balloon across 6 rounds (~2.4 MiB) of young allocation!
    let committed_after_churn = gc.arena().committed_blocks();
    assert!(
        committed_after_churn <= committed_after_full + 4,
        "GEN_MIXED space reuse failed: committed grew from {committed_after_full} to {committed_after_churn}"
    );

    // Drop all remaining old roots and run Full GC: every GEN_MIXED block must reclaim to 0!
    for (hdr, root) in kept_old {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    gc.verify_heap()?;
    let stats = gc.statistics()?;
    assert_eq!(stats.live_objects, 0);
    assert_eq!(stats.bytes_managed, 0);
    assert_eq!(gc.arena().committed_blocks(), 0);
    Ok(())
}

#[test]
fn gen_mixed_preserves_old_drop_objects_while_dropping_dead_young_neighbors() -> Result<()> {
    struct DropCounter {
        is_old_tag: bool,
        old_drops: Arc<AtomicUsize>,
        young_drops: Arc<AtomicUsize>,
        _pad: [u64; 24],
    }

    impl Drop for DropCounter {
        fn drop(&mut self) {
            if self.is_old_tag {
                self.old_drops.fetch_add(1, Ordering::Relaxed);
            } else {
                self.young_drops.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    // SAFETY: `DropCounter` holds no GC-managed references.
    unsafe impl Trace for DropCounter {
        fn trace(&self, _gc: &GarbageCollector) {}
    }

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .promotion_age(1)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let old_drops = Arc::new(AtomicUsize::new(0));
    let young_drops = Arc::new(AtomicUsize::new(0));

    // Allocate 200 DropCounters (~1 block) and promote them to OLD, then drop 75% via Full GC
    // so the block enters `GEN_MIXED` with 50 pinned old DropCounters.
    let mut initial = Vec::with_capacity(200);
    for _ in 0..200 {
        initial.push(
            Gc::new(
                &gc,
                DropCounter {
                    is_old_tag: true,
                    old_drops: old_drops.clone(),
                    young_drops: young_drops.clone(),
                    _pad: [0u64; 24],
                },
            )
            .into_rooted(),
        );
    }
    run_young(&gc);
    run_young(&gc);

    let mut kept_old = Vec::new();
    for (i, item) in initial.into_iter().enumerate() {
        if i % 4 == 0 {
            kept_old.push(item);
        }
    }
    gc.collect_full()?;
    assert_eq!(old_drops.load(Ordering::Relaxed), 150);

    // Allocate 120 transient young DropCounters into the free holes of the same `GEN_MIXED` block!
    for _ in 0..120 {
        let transient = Gc::new(
            &gc,
            DropCounter {
                is_old_tag: false,
                old_drops: old_drops.clone(),
                young_drops: young_drops.clone(),
                _pad: [0u64; 24],
            },
        )
        .into_rooted();
        drop(transient);
    }

    // Young GC MUST drop all 120 dead young neighbors while keeping all 50 old objects intact!
    run_young(&gc);
    gc.verify_heap()?;
    assert_eq!(old_drops.load(Ordering::Relaxed), 150);
    assert_eq!(young_drops.load(Ordering::Relaxed), 120);

    // Now drop the remaining 50 old objects and run Full GC.
    drop(kept_old);
    gc.collect_full()?;
    gc.verify_heap()?;
    assert_eq!(old_drops.load(Ordering::Relaxed), 200);
    assert_eq!(young_drops.load(Ordering::Relaxed), 120);
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn moderately_sparse_old_blocks_populate_old_recyclable_pool() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .promotion_age(1)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let line_tid = register_line_node_type(&gc);

    // Fill 1 block completely (248 × 256 B objects = 248 live lines), promote to GEN_OLD.
    let mut roots = Vec::with_capacity(248);
    for _ in 0..248 {
        roots.push(gc.alloc_flat_zeroed_rooted(256, line_tid, 0, 0)?);
    }
    run_young(&gc);
    run_young(&gc);

    // Drop 30 objects so 218 live lines remain (`OLD_RECYCLE_LINE_LIMIT (200) < 218 <= RECYCLE_LINE_LIMIT (232)`).
    for (hdr, root) in roots.drain(218..) {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    gc.verify_heap()?;

    // Block stays pure `GEN_OLD` (zero Young sweep cost) AND is exposed via `acquire_old_recyclable_block()`!
    let blk = gc
        .arena()
        .acquire_old_recyclable_block()
        .expect("expected 218-line GEN_OLD block in old_recyclable_blocks pool");
    assert_eq!(
        // SAFETY: `blk` was exclusively claimed from the old-recyclable pool.
        unsafe { (&*blk).generation.load(Ordering::Acquire) },
        GEN_OLD
    );
    // Return block state to FULL before final teardown.
    // SAFETY: `blk` is exclusively owned by this test until state transitions back to FULL.
    unsafe {
        (&*blk)
            .state
            .store(ristretto_gc::arena::BLOCK_STATE_FULL, Ordering::Release);
    }

    for (hdr, root) in roots {
        gc.unroot_flat_header(root, hdr);
    }
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn concurrent_multithreaded_gen_mixed_churn_passes_heap_verifier() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .promotion_age(1)
            .allocation_threshold(256 * 1024)
            .full_collection_interval(4)
            .verify_heap(true)
            .build(),
    );
    gc.start();
    let line_tid = register_line_node_type(&gc);
    let small_tid = register_small_node_type(&gc);

    // Seed sparse `GEN_MIXED` old blocks.
    let mut old_nodes = Vec::new();
    let mut all_initial = Vec::new();
    for _ in 0..(248 * 6) {
        all_initial.push(gc.alloc_flat_zeroed_rooted(256, line_tid, 0, 0)?);
    }
    run_young(&gc);
    run_young(&gc);
    for (idx, (hdr, root)) in all_initial.into_iter().enumerate() {
        if idx % 5 == 0 {
            old_nodes.push((hdr, root));
        } else {
            gc.unroot_flat_header(root, hdr);
        }
    }
    gc.collect_full()?;

    let old_ptrs: Arc<Vec<usize>> = Arc::new(old_nodes.iter().map(|(h, _)| *h as usize).collect());
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();

    for tid in 0..4usize {
        let gc_c = gc.clone();
        let old_ptrs_c = old_ptrs.clone();
        let stop_c = stop.clone();
        handles.push(thread::spawn(move || {
            let ctx = gc_c.register_context();
            let mut iter = 0usize;
            while !stop_c.load(Ordering::Relaxed) && iter < 400 {
                ctx.with(|| {
                    let Ok((child, root)) = gc_c.alloc_flat_zeroed_rooted(32, small_tid, 0, 0)
                    else {
                        return;
                    };
                    let owner_idx = (tid * 37 + iter) % old_ptrs_c.len();
                    let owner = *old_ptrs_c.get(owner_idx).expect("owner ptr") as *mut ObjectHeader;
                    store_ref_with_barrier(&gc_c, owner, 16, child);
                    gc_c.unroot_flat_header(root, child);
                });
                iter += 1;
            }
        }));
    }

    for _ in 0..6 {
        run_young(&gc);
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().expect("mutator thread panicked");
    }

    gc.collect_full()?;
    gc.verify_heap()?;

    for (hdr, root) in old_nodes {
        gc.unroot_flat_header(root, hdr);
    }
    gc.stop()?;
    gc.verify_heap()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn old_large_immix_ref_array_retains_dirty_cards_above_chunk_threshold() -> Result<()> {
    // 1,024-element ReferenceArray = 8,208 B (<= 16 KiB Immix limit, > 512 chunk threshold).
    const ARRAY_LEN: usize = 1024;
    const TARGET_IDX: usize = 607;

    // Regression test: an Immix `ReferenceArray` with `len > REF_ARRAY_CHUNK_THRESHOLD (512)`
    // promoted to OLD/MIXED must scan dirty cards covering indices `>= 512` synchronously so
    // `CARD_SCAN_SAW_YOUNG` keeps those cards dirty across consecutive minor collections.
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(1)
            .promotion_age(3)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .verify_heap(true)
            .build(),
    );
    let ref_arr_tid = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::ReferenceArray,
        instance_size: u32::try_from(ristretto_gc::HEADER_SIZE).unwrap_or(16),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 109,
        klass_owner: None,
    });
    let small_tid = register_small_node_type(&gc);

    let total_size = ristretto_gc::HEADER_SIZE + ARRAY_LEN * size_of::<HeapRef>();
    let (arr_hdr, arr_root) = gc.alloc_flat_zeroed_rooted(
        total_size,
        ref_arr_tid,
        u32::try_from(ARRAY_LEN).unwrap_or(u32::MAX),
        0,
    )?;

    // Promote the array into OLD/MIXED via Full GC (and 3 young cycles to reach promotion_age).
    for _ in 0..3 {
        run_young(&gc);
    }
    gc.collect_full()?;
    // SAFETY: `arr_hdr` is rooted by `arr_root`.
    assert!(unsafe { (&*arr_hdr).is_old() });

    // Allocate a fresh YOUNG object reachable ONLY through `arr[607]` (index > 512).
    let (young_hdr, young_root) = gc.alloc_flat_zeroed_rooted(32, small_tid, 0x5A5A, 0)?;
    let slot_offset = ristretto_gc::HEADER_SIZE + TARGET_IDX * size_of::<HeapRef>();
    store_ref_with_barrier(&gc, arr_hdr, slot_offset, young_hdr);
    gc.unroot_flat_header(young_root, young_hdr);
    // SAFETY: `young_hdr` is newly allocated and not yet promoted.
    assert!(unsafe { !(&*young_hdr).is_old() });

    // Two consecutive Young GCs (promotion_age == 3 so `young_hdr` stays young across Young #1
    // and Young #2): card covering index 607 MUST stay dirty after Young #1 so Young #2 still
    // traces `young_hdr` and `verify_heap` reports zero generational card violations!
    run_young(&gc);
    gc.verify_heap()?;
    run_young(&gc);
    gc.verify_heap()?;

    // SAFETY: `arr_hdr` is rooted and `slot_offset` is a valid element slot.
    let loaded = unsafe {
        (&*arr_hdr
            .cast::<u8>()
            .add(slot_offset)
            .cast::<AtomicPtr<ObjectHeader>>())
            .load(Ordering::Acquire)
    };
    assert_eq!(loaded, young_hdr);
    // SAFETY: `young_hdr` must still be live and intact after two minor cycles.
    assert_eq!(unsafe { (&*loaded).aux }, 0x5A5A);

    gc.unroot_flat_header(arr_root, arr_hdr);
    gc.collect_full()?;
    gc.verify_heap()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}
