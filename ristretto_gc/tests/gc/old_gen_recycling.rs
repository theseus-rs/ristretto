//! Non-moving old-generation line-recycling regression tests.
//!
//! Verifies that sparse `GEN_OLD` Immix blocks (`live_lines <= RECYCLE_LINE_LIMIT`)
//! reclaim and reuse their free 256-byte line holes for new allocations without
//! moving objects, preserving zero read barriers, generational write barriers,
//! exact `Drop`/`Finalize` execution, and bounded committed block footprint.

#![expect(
    clippy::panic_in_result_fn,
    clippy::too_many_lines,
    reason = "integration tests verify multi-phase GC lifecycles inline"
)]

use ristretto_gc::arena::BLOCK_MASK;
use ristretto_gc::sync::RwLock;
use ristretto_gc::{
    Configuration, Finalize, FlatObjectKind, GarbageCollector, Gc, HEADER_SIZE, HeapRef,
    ObjectHeader, Result, Trace, TypeDescriptor,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// Inline 512-byte payload (occupies 2 Immix lines per object, ~120 objects per 64 KiB block).
struct PaddedBlockItem {
    id: u64,
    pad: [u64; 63],
}

// SAFETY: `PaddedBlockItem` contains only primitive integers.
#[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
unsafe impl Trace for PaddedBlockItem {
    fn may_contain_gc_references() -> bool {
        false
    }
    fn trace(&self, _collector: &GarbageCollector) {}
}

struct TrackedNode {
    id: u64,
    edges: RwLock<Vec<Gc<Self>>>,
    finalized: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    _pad: [u64; 60],
}

// SAFETY: all managed child edges inside `self.edges` are traced and paired with `attach`/`root`/`unroot`.
#[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
unsafe impl Trace for TrackedNode {
    fn root(&mut self) {
        self.edges.root();
    }
    fn trace(&self, collector: &GarbageCollector) {
        self.edges.trace(collector);
    }
    unsafe fn attach(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
        // SAFETY: `self.edges` belongs to the live managed parent described by `owner`.
        unsafe {
            Trace::attach(&mut self.edges, owner);
        }
    }
    unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
        // SAFETY: `self.edges` belongs to the live managed parent described by `owner`.
        unsafe {
            Trace::unroot(&mut self.edges, owner);
        }
    }
}

impl Finalize for TrackedNode {
    fn finalize(&self) {
        self.finalized.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for TrackedNode {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

fn run_young(gc: &GarbageCollector) {
    gc.collect_young();
    while !gc.step() {}
}

fn block_base_of<T>(handle: &Gc<T>) -> usize {
    (handle.as_ptr() as usize) & !BLOCK_MASK
}

fn is_young<T>(gc: &GarbageCollector, handle: &Gc<T>) -> bool {
    let Some(header) = gc
        .arena()
        .header_from_payload_addr(handle.as_ptr() as usize)
    else {
        return false;
    };
    #[expect(
        unsafe_code,
        reason = "reading generation flag from validated ObjectHeader"
    )]
    // SAFETY: `header` was validated against active storage with original allocation provenance
    // and `handle` roots the object for the duration of this call.
    unsafe {
        !(&*header).is_old()
    }
}

#[test]
fn sparse_old_gen_blocks_are_recycled_without_unbounded_block_growth() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(2)
            .build(),
    );

    // Allocate enough 528-byte objects to fill multiple 64 KiB blocks densely (>= 128 live lines)
    // so every block promotes into `GEN_OLD`.
    let target_blocks: usize = if cfg!(miri) { 3 } else { 32 };
    let objects_per_block: usize = 120;
    let total_initial = target_blocks * objects_per_block;

    let mut initial = Vec::with_capacity(total_initial);
    for idx in 0..total_initial {
        initial.push(
            Gc::new(
                &gc,
                PaddedBlockItem {
                    id: idx as u64,
                    pad: [idx as u64; 63],
                },
            )
            .into_rooted(),
        );
    }

    // Promote dense blocks to `GEN_OLD` (2 young collections == promotion_age).
    run_young(&gc);
    run_young(&gc);

    // Group handles by enclosing 64 KiB block and retain ONLY 1 survivor per block (>99% dead!).
    let mut seen_blocks = std::collections::HashSet::new();
    let mut pinned_old = Vec::new();
    for obj in initial {
        let base = block_base_of(&obj);
        if seen_blocks.insert(base) {
            assert!(
                !is_young(&gc, &obj),
                "dense block survivor must be promoted to GEN_OLD"
            );
            pinned_old.push(obj);
        }
    }
    assert!(
        pinned_old.len() >= target_blocks.saturating_sub(1),
        "expected at least {} distinct promoted old blocks, got {}",
        target_blocks.saturating_sub(1),
        pinned_old.len()
    );

    // Full GC sweeps the 99% dead old objects while keeping 1 survivor pinned in each old block.
    gc.collect_full()?;
    let committed_after_sparse_full = gc.arena().committed_blocks();
    let recyclable_old_after_full = gc.arena().recyclable_old_blocks();
    assert!(
        recyclable_old_after_full >= pinned_old.len(),
        "expected sparse GEN_OLD blocks to enter recyclable_old_blocks (got {recyclable_old_after_full}, pinned={})",
        pinned_old.len()
    );
    assert_eq!(gc.statistics()?.live_objects, pinned_old.len());

    // Allocate several full waves of fresh objects totaling ~4x the entire block pool while
    // retaining all pinned GEN_OLD survivors. Recycled old-gen holes must absorb these
    // allocations so committed blocks remain bounded instead of growing linearly.
    let waves: usize = if cfg!(miri) { 2 } else { 5 };
    let wave_objects = pinned_old.len() * (objects_per_block / 2);
    let mut reused_old_block_hits = 0usize;
    let mut peak_committed = committed_after_sparse_full;

    for wave in 0..waves {
        let mut temp = Vec::with_capacity(wave_objects);
        for idx in 0..wave_objects {
            let item = Gc::new(
                &gc,
                PaddedBlockItem {
                    id: ((wave + 1) * 100_000 + idx) as u64,
                    pad: [0x5Au64; 63],
                },
            )
            .into_rooted();
            if seen_blocks.contains(&block_base_of(&item)) {
                reused_old_block_hits += 1;
            }
            temp.push(item);
        }
        peak_committed = peak_committed.max(gc.arena().committed_blocks());
        drop(temp);
        // Young GC alone must sweep the newly allocated dead young objects out of the
        // recycled GEN_OLD holes and return the sparse GEN_OLD blocks to the recyclable pool!
        run_young(&gc);
        assert_eq!(gc.statistics()?.live_objects, pinned_old.len());
    }

    assert!(
        reused_old_block_hits > 0,
        "new allocations must reuse free 256 B holes inside sparse GEN_OLD blocks"
    );
    // Without old-gen recycling, every wave would commit fresh blocks (growing by `waves * blocks/2`).
    // With old-gen recycling, committed blocks stays tightly bounded around the sparse old blocks.
    assert!(
        peak_committed <= committed_after_sparse_full + 4,
        "committed blocks grew unboundedly: initial={committed_after_sparse_full}, peak={peak_committed}"
    );

    // Every pinned GEN_OLD survivor must remain intact and uncorrupted.
    for obj in &pinned_old {
        assert!(!is_young(&gc, obj));
        assert_eq!(obj.pad[0], obj.id);
        assert_eq!(obj.pad[62], obj.id);
    }

    // Releasing all pinned old survivors and running Full GC must reclaim every block.
    drop(pinned_old);
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    assert_eq!(gc.arena().committed_blocks(), 0);
    Ok(())
}

#[test]
fn old_to_young_references_and_drops_in_recycled_old_blocks() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(2)
            .build(),
    );

    let old_finalized = Arc::new(AtomicUsize::new(0));
    let old_dropped = Arc::new(AtomicUsize::new(0));
    let young_finalized = Arc::new(AtomicUsize::new(0));
    let young_dropped = Arc::new(AtomicUsize::new(0));

    // Fill 2+ blocks densely with TrackedNodes (with Finalize + Drop) and promote to GEN_OLD.
    let initial_count: usize = if cfg!(miri) { 140 } else { 300 };
    let mut initial = Vec::with_capacity(initial_count);
    for idx in 0..initial_count {
        initial.push(
            Gc::new_with_finalizer(
                &gc,
                TrackedNode {
                    id: idx as u64,
                    edges: RwLock::new(Vec::new()),
                    finalized: old_finalized.clone(),
                    dropped: old_dropped.clone(),
                    _pad: [idx as u64; 60],
                },
            )
            .into_rooted(),
        );
    }

    run_young(&gc);
    run_young(&gc);

    // Keep 1 promoted GEN_OLD parent per block; drop all remaining ~99% old objects.
    let mut old_blocks = std::collections::HashSet::new();
    let mut old_parents = Vec::new();
    for node in initial {
        let base = block_base_of(&node);
        if old_blocks.insert(base) {
            assert!(!is_young(&gc, &node));
            old_parents.push(node);
        }
    }
    let dropped_old_expected = initial_count - old_parents.len();

    gc.collect_full()?;
    assert_eq!(old_finalized.load(Ordering::Relaxed), dropped_old_expected);
    assert_eq!(old_dropped.load(Ordering::Relaxed), dropped_old_expected);
    assert!(gc.arena().recyclable_old_blocks() >= old_parents.len());

    // Allocate both retained young children (reachable ONLY through an old parent's write barrier)
    // and unreferenced ephemeral young objects into the recycled GEN_OLD holes!
    let mut shared_block_young_found = false;
    let ephemeral_count = 32usize;
    for idx in 0..ephemeral_count {
        let ephemeral = Gc::new_with_finalizer(
            &gc,
            TrackedNode {
                id: 10_000 + idx as u64,
                edges: RwLock::new(Vec::new()),
                finalized: young_finalized.clone(),
                dropped: young_dropped.clone(),
                _pad: [0xAA; 60],
            },
        );
        if old_blocks.contains(&block_base_of(&ephemeral)) {
            shared_block_young_found = true;
        }
        assert!(is_young(&gc, &ephemeral));
        drop(ephemeral);
    }

    for (idx, parent) in old_parents.iter().enumerate() {
        let child = Gc::new_with_finalizer(
            &gc,
            TrackedNode {
                id: 50_000 + idx as u64,
                edges: RwLock::new(Vec::new()),
                finalized: young_finalized.clone(),
                dropped: young_dropped.clone(),
                _pad: [0xBB; 60],
            },
        )
        .into_rooted();
        if old_blocks.contains(&block_base_of(&child)) {
            shared_block_young_found = true;
        }
        assert!(is_young(&gc, &child));
        parent.edges.write().push(child);
    }

    assert!(
        shared_block_young_found,
        "young allocations must land inside recycled GEN_OLD blocks"
    );

    // Young GC #1:
    // - Must finalize + drop all `ephemeral_count` dead young objects inside the mixed GEN_OLD blocks.
    // - Must NOT finalize or drop ANY surviving GEN_OLD parent sharing those same DropLists!
    // - Must retain all young children referenced via GEN_OLD parent write barriers!
    run_young(&gc);
    assert_eq!(old_finalized.load(Ordering::Relaxed), dropped_old_expected);
    assert_eq!(old_dropped.load(Ordering::Relaxed), dropped_old_expected);
    assert_eq!(young_finalized.load(Ordering::Relaxed), ephemeral_count);
    assert_eq!(young_dropped.load(Ordering::Relaxed), ephemeral_count);

    // Verify all children survived and are still readable through their GEN_OLD parents.
    for (idx, parent) in old_parents.iter().enumerate() {
        let guard = parent.edges.read();
        assert_eq!(guard.len(), 1);
        let child = guard.first().expect("retained young child").rooted_clone();
        assert_eq!(child.id, 50_000 + idx as u64);
    }

    // Young GC #2 promotes surviving young children inside the recycled GEN_OLD blocks into OLD.
    run_young(&gc);
    for (idx, parent) in old_parents.iter().enumerate() {
        let guard = parent.edges.read();
        let child = guard.first().expect("promoted child").rooted_clone();
        assert_eq!(child.id, 50_000 + idx as u64);
        assert!(
            !is_young(&gc, &child),
            "young survivor inside mixed GEN_OLD block should promote after promotion_age cycles"
        );
    }

    // Drop all old parents -> Full GC must finalize & drop all remaining old parents and promoted children!
    let expected_total_young = ephemeral_count + old_parents.len();
    drop(old_parents);
    gc.collect_full()?;
    assert_eq!(old_finalized.load(Ordering::Relaxed), initial_count);
    assert_eq!(old_dropped.load(Ordering::Relaxed), initial_count);
    assert_eq!(
        young_finalized.load(Ordering::Relaxed),
        expected_total_young
    );
    assert_eq!(young_dropped.load(Ordering::Relaxed), expected_total_young);
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
#[expect(
    unsafe_code,
    reason = "exercises flat JVM instances and write barriers in recycled GEN_OLD blocks"
)]
fn flat_jvm_objects_recycle_sparse_old_blocks_and_trace_card_edges() -> Result<()> {
    const NODE_NEXT_OFFSET: usize = HEADER_SIZE;
    const NODE_VALUE_OFFSET: usize = HEADER_SIZE + size_of::<HeapRef>();
    const NODE_SIZE: usize = 512;

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(1)
            .build(),
    );
    let node_ty = gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(NODE_SIZE).unwrap_or(512),
        ref_offsets: vec![u32::try_from(NODE_NEXT_OFFSET).unwrap_or(16)].into_boxed_slice(),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 0x2001,
        klass_owner: None,
    });
    let ctx = gc.register_context();

    let set_value = |href: HeapRef, val: i32| {
        // SAFETY: `NODE_VALUE_OFFSET` is aligned inside the 512-byte flat Node.
        #[expect(clippy::cast_ptr_alignment)]
        unsafe {
            href.0
                .cast::<u8>()
                .add(NODE_VALUE_OFFSET)
                .cast::<i32>()
                .write(val);
        }
    };
    let get_value = |href: HeapRef| {
        // SAFETY: `NODE_VALUE_OFFSET` is aligned inside the 512-byte flat Node.
        #[expect(clippy::cast_ptr_alignment)]
        unsafe {
            href.0
                .cast::<u8>()
                .add(NODE_VALUE_OFFSET)
                .cast::<i32>()
                .read()
        }
    };
    let set_next = |owner: HeapRef, next: HeapRef| {
        // SAFETY: `NODE_NEXT_OFFSET` is aligned inside the 512-byte flat Node.
        let slot = unsafe {
            &*owner
                .0
                .cast::<u8>()
                .add(NODE_NEXT_OFFSET)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        let old = HeapRef(slot.swap(next.0, Ordering::AcqRel));
        gc.write_barrier_ref(owner, std::ptr::from_ref(slot) as usize, old);
    };
    let get_next = |owner: HeapRef| {
        // SAFETY: `NODE_NEXT_OFFSET` is aligned inside the 512-byte flat Node.
        let slot = unsafe {
            &*owner
                .0
                .cast::<u8>()
                .add(NODE_NEXT_OFFSET)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        HeapRef(slot.load(Ordering::Acquire))
    };

    // Fill 2+ dense flat blocks (~260 x 512B objects) and promote to GEN_OLD.
    let mut old_roots: Vec<(HeapRef, ristretto_gc::GlobalRootSlot)> = Vec::new();
    let mut seen_blocks = std::collections::HashSet::new();
    let mut temp_handles = Vec::new();
    let dense_count: usize = if cfg!(miri) { 140 } else { 260 };

    ctx.with_handle_scope(|dense_scope| -> Result<()> {
        for idx in 0..dense_count {
            let obj = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
            set_value(obj, i32::try_from(idx).unwrap_or(0));
            let rooted = dense_scope.root(obj);
            temp_handles.push(rooted.as_ref());
        }
        ctx.flush();
        run_young(&gc);
        for &href in &temp_handles {
            let base = (href.0 as usize) & !BLOCK_MASK;
            if seen_blocks.insert(base) {
                // SAFETY: `href` is rooted in `dense_scope`.
                assert!(unsafe { (&*href.0).is_old() });
                let slot = gc.root_flat_header(href.0);
                old_roots.push((href, slot));
            }
        }
        Ok(())
    })?;

    // Full GC sweeps 99% of flat objects, leaving 1 GEN_OLD flat object per block.
    ctx.flush();
    gc.collect_full()?;
    assert!(gc.arena().recyclable_old_blocks() >= old_roots.len());
    let committed_baseline = gc.arena().committed_blocks();

    // Allocate dead young flat objects AND live young flat children linked from the GEN_OLD
    // flat objects inside the recycled GEN_OLD blocks.
    ctx.with_handle_scope(|_| -> Result<()> {
        let mut reused_flat_old_block = false;
        for _ in 0..64 {
            let dead_young = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
            set_value(dead_young, -1);
            if seen_blocks.contains(&((dead_young.0 as usize) & !BLOCK_MASK)) {
                reused_flat_old_block = true;
            }
        }
        for (idx, &(old_root, _)) in old_roots.iter().enumerate() {
            let young_child = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
            set_value(young_child, 9000 + i32::try_from(idx).unwrap_or(0));
            if seen_blocks.contains(&((young_child.0 as usize) & !BLOCK_MASK)) {
                reused_flat_old_block = true;
            }
            // SAFETY: `young_child` is newly allocated and not yet promoted.
            assert!(unsafe { !(&*young_child.0).is_old() });
            set_next(old_root, young_child);
        }

        assert!(reused_flat_old_block);
        assert_eq!(gc.arena().committed_blocks(), committed_baseline);

        // Young GC must sweep the 64 dead young flat objects while keeping every `young_child`
        // reachable through its GEN_OLD flat parent's dirty card!
        ctx.flush();
        run_young(&gc);
        assert_eq!(gc.statistics()?.live_objects, old_roots.len() * 2);

        for (idx, &(old_root, _)) in old_roots.iter().enumerate() {
            let child = get_next(old_root);
            assert!(!child.is_null());
            assert_eq!(get_value(child), 9000 + i32::try_from(idx).unwrap_or(0));
        }
        Ok(())
    })?;

    for (href, slot) in old_roots {
        gc.unroot_flat_header(slot, href.0);
    }

    ctx.flush();
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    assert_eq!(gc.arena().committed_blocks(), 0);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn concurrent_old_gen_recycling_under_background_gc() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .max_heap_bytes(32 * 1024 * 1024)
            .allocation_threshold(128 * 1024)
            .full_collection_interval(4)
            .promotion_age(1)
            .build(),
    );

    let old_finalized = Arc::new(AtomicUsize::new(0));
    let old_dropped = Arc::new(AtomicUsize::new(0));

    // Seed sparse promoted GEN_OLD blocks before starting background workers.
    let seed_count: usize = if cfg!(miri) { 130 } else { 600 };
    let mut seed = Vec::with_capacity(seed_count);
    for idx in 0..seed_count {
        seed.push(
            Gc::new_with_finalizer(
                &gc,
                TrackedNode {
                    id: idx as u64,
                    edges: RwLock::new(Vec::new()),
                    finalized: old_finalized.clone(),
                    dropped: old_dropped.clone(),
                    _pad: [idx as u64; 60],
                },
            )
            .into_rooted(),
        );
    }
    run_young(&gc);

    let mut seen_blocks = std::collections::HashSet::new();
    let mut pinned = Vec::new();
    for obj in seed {
        if seen_blocks.insert(block_base_of(&obj)) {
            pinned.push(obj);
        }
    }
    gc.collect_full()?;
    let pinned = Arc::new(pinned);

    gc.start();
    let worker_drops = Arc::new(AtomicUsize::new(0));
    let worker_finalized = Arc::new(AtomicUsize::new(0));
    let threads = if cfg!(miri) { 2 } else { 4 };
    let iters = if cfg!(miri) { 20 } else { 250 };

    std::thread::scope(|scope| {
        for tid in 0..threads {
            let gc = gc.clone();
            let pinned = pinned.clone();
            let worker_drops = worker_drops.clone();
            let worker_finalized = worker_finalized.clone();
            scope.spawn(move || {
                let ctx = gc.register_context();
                ctx.with(|| {
                    for iter in 0..iters {
                        let child = Gc::new_with_finalizer(
                            &gc,
                            TrackedNode {
                                id: (tid * 10_000 + iter) as u64,
                                edges: RwLock::new(Vec::new()),
                                finalized: worker_finalized.clone(),
                                dropped: worker_drops.clone(),
                                _pad: [0xCC; 60],
                            },
                        )
                        .into_rooted();
                        if let Some(parent) = pinned.get((tid + iter) % pinned.len()) {
                            let mut guard = parent.edges.write();
                            guard.clear();
                            guard.push(child.rooted_clone());
                        }
                        if iter % 16 == 0 {
                            gc.collect_young();
                        }
                    }
                });
            });
        }
    });

    gc.stop()?;
    for parent in pinned.iter() {
        parent.edges.write().clear();
    }
    drop(pinned);
    gc.collect_full()?;
    gc.collect_full()?;

    assert_eq!(old_finalized.load(Ordering::Relaxed), seed_count);
    assert_eq!(old_dropped.load(Ordering::Relaxed), seed_count);
    assert_eq!(worker_finalized.load(Ordering::Relaxed), threads * iters);
    assert_eq!(worker_drops.load(Ordering::Relaxed), threads * iters);
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
fn multi_wave_mixed_young_recycling_preserves_old_and_surviving_young_lines() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(3)
            .build(),
    );

    // Promote 2 dense blocks to GEN_OLD (3 young cycles == promotion_age).
    let dense_count: usize = if cfg!(miri) { 140 } else { 260 };
    let mut initial = Vec::with_capacity(dense_count);
    for idx in 0..dense_count {
        initial.push(
            Gc::new(
                &gc,
                PaddedBlockItem {
                    id: idx as u64,
                    pad: [idx as u64; 63],
                },
            )
            .into_rooted(),
        );
    }
    for _ in 0..3 {
        run_young(&gc);
    }

    let mut old_blocks = std::collections::HashSet::new();
    let mut pinned_old = Vec::new();
    for obj in initial {
        if old_blocks.insert(block_base_of(&obj)) {
            assert!(!is_young(&gc, &obj));
            pinned_old.push(obj);
        }
    }
    gc.collect_full()?;
    let baseline_committed = gc.arena().committed_blocks();

    // Wave 1: allocate surviving young objects into recycled GEN_OLD holes.
    let mut wave1 = Vec::new();
    for idx in 0..16u64 {
        let obj = Gc::new(
            &gc,
            PaddedBlockItem {
                id: 1000 + idx,
                pad: [1000 + idx; 63],
            },
        )
        .into_rooted();
        assert!(is_young(&gc, &obj));
        wave1.push(obj);
    }
    // Young GC #1: wave1 survives (age 1 < 3 -> stays young inside mixed GEN_OLD block!).
    run_young(&gc);
    for obj in &wave1 {
        assert!(is_young(&gc, obj));
        assert_eq!(obj.pad[0], obj.id);
    }

    // Wave 2: allocate ephemeral young objects into the REMAINING free holes of the same
    // mixed GEN_OLD blocks; must not overwrite either pinned_old OR wave1!
    let mut wave2_temp = Vec::new();
    for idx in 0..32u64 {
        wave2_temp.push(
            Gc::new(
                &gc,
                PaddedBlockItem {
                    id: 2000 + idx,
                    pad: [0xDD; 63],
                },
            )
            .into_rooted(),
        );
    }
    drop(wave2_temp);

    // Young GC #2: sweeps dead wave2 while preserving pinned_old and wave1 (age 2 < 3).
    run_young(&gc);
    assert_eq!(
        gc.statistics()?.live_objects,
        pinned_old.len() + wave1.len()
    );
    for obj in &pinned_old {
        assert_eq!(obj.pad[0], obj.id);
    }
    for obj in &wave1 {
        assert_eq!(obj.pad[0], obj.id);
    }

    // Young GC #3: wave1 reaches age 3 -> promotes in place into GEN_OLD!
    run_young(&gc);
    for obj in &wave1 {
        assert!(!is_young(&gc, obj));
        assert_eq!(obj.pad[0], obj.id);
    }
    assert!(gc.arena().committed_blocks() <= baseline_committed + 1);

    drop(wave1);
    drop(pinned_old);
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    assert_eq!(gc.arena().committed_blocks(), 0);
    Ok(())
}
