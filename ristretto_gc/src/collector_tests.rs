use super::*;

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn final_mark_drain_traces_descendants_after_satb_closes() -> Result<()> {
    for kind in [CollectionKind::Young, CollectionKind::Full] {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .allocation_threshold(usize::MAX)
                .build(),
        );
        let leaf = Gc::new(&gc, 42u64).into_rooted();
        let leaf_header = leaf.header_ptr();
        let child = Gc::new(&gc, vec![leaf]).into_rooted();
        let child_header = child.header_ptr();
        let parent = Gc::new(&gc, vec![child]).into_rooted();

        gc.retire_idle_and_self_tlabs();
        let cycle_id = {
            let mut cycle = lock(&gc.cycle);
            gc.begin_cycle_locked(&mut cycle, kind, CycleTriggerReason::Explicit);
            cycle.stage = CycleStage::RefProcess;
            cycle.cycle_id
        };
        // Model a barrier that queues the parent just before reference processing
        // closes SATB. Its descendants still require transitive tracing afterward.
        gc.enqueue_mark_root(parent.header_ptr());
        gc.satb_active.store(0, Ordering::Release);
        assert!(gc.drain_mark_queue(kind, cycle_id, true));
        assert!(gc.is_live_for_cycle(child_header, kind, cycle_id));
        assert!(gc.is_live_for_cycle(leaf_header, kind, cycle_id));

        lock(&gc.cycle).stage = CycleStage::Sweeping;
        while lock(&gc.cycle).stage == CycleStage::Sweeping {
            gc.step();
        }
        let child = parent.first().expect("child").rooted_clone();
        let leaf = child.first().expect("leaf").rooted_clone();
        assert_eq!(*leaf, 42);
        drop((leaf, child, parent));
        gc.collect_full()?;
        assert_eq!(gc.statistics()?.live_objects, 0);
    }
    Ok(())
}

#[test]
#[cfg(all(not(target_family = "wasm"), not(miri)))]
fn final_mark_drain_waits_for_admitted_mutator_work() {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let leaf = Gc::new(&gc, 42u64).into_rooted();
    let leaf_header = leaf.header_ptr();
    let parent = Gc::new(&gc, vec![leaf]).into_rooted();
    gc.retire_idle_and_self_tlabs();
    let cycle_id = {
        let mut cycle = lock(&gc.cycle);
        gc.begin_cycle_locked(
            &mut cycle,
            CollectionKind::Full,
            CycleTriggerReason::Explicit,
        );
        cycle.stage = CycleStage::RefProcess;
        cycle.cycle_id
    };
    let barrier = gc.begin_mark_barrier().expect("marking admission is open");
    thread::scope(|scope| {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let collector = &gc;
        scope.spawn(move || {
            collector.execute_ref_process(CollectionKind::Full, cycle_id);
            done_tx.send(()).expect("receiver is live");
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "sweep must wait for admitted work"
        );
        assert_eq!(
            gc.satb_active.load(Ordering::Acquire),
            1,
            "SATB must remain enabled while admitted work is outstanding"
        );
        // The mutator had already observed active marking but had not published
        // its parent when the collector first observed an empty queue.
        gc.enqueue_mark_root(parent.header_ptr());
        drop(barrier);
        done_rx.recv().expect("reference processing completes");
    });
    assert!(gc.begin_mark_barrier().is_none(), "new admission is closed");
    assert!(gc.is_live_for_cycle(leaf_header, CollectionKind::Full, cycle_id));
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn weak_target_in_allocating_block_retains_its_sweepable_children() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let leaf = Gc::new(&gc, 42u64).into_rooted();
    let leaf_header = leaf.header_ptr();
    let leaf_id = leaf.identity();
    gc.retire_idle_and_self_tlabs();
    let parent = Gc::new(&gc, vec![leaf]).into_rooted();
    let weak = crate::GcWeak::new(&parent, ReferenceKind::Weak, 0);
    drop(parent);

    // A different attached mutator can retain its allocation block across the
    // cycle snapshot. Model that boundary without retiring the parent's TLAB.
    {
        let mut cycle = lock(&gc.cycle);
        gc.begin_cycle_locked(
            &mut cycle,
            CollectionKind::Full,
            CycleTriggerReason::Explicit,
        );
    }
    while !gc.step() {}
    let parent = weak.upgrade().expect("allocation block remains live");
    assert!(
        gc.is_live_header_with_id(leaf_header, leaf_id),
        "an upgradeable parent must retain its children in swept blocks"
    );
    assert_eq!(**parent.first().expect("leaf"), 42);
    drop(parent);
    gc.collect_full()?;
    assert!(weak.is_cleared());
    Ok(())
}

#[test]
fn scheduling_headroom_tracks_managed_bytes_across_a_full_collection() {
    const LIMIT: usize = 1024 * 1024;
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(LIMIT)
            .predictive_collection(true)
            .build(),
    );
    let initial = gc.scheduling_statistics();
    assert!(initial.enabled);
    assert_eq!(initial.headroom_bytes, LIMIT);
    let value = Vec::from([31u32; 8]);
    let charge = Gc::allocation_size(&value).expect("managed charge");
    let root = Gc::try_new(&gc, value).expect("allocate vector");
    gc.collect_full().expect("complete collection");
    let live = gc.scheduling_statistics();
    assert_eq!(live.live_bytes, charge);
    assert_eq!(live.headroom_bytes, LIMIT - charge);
    drop(root);
    gc.collect_full().expect("complete collection");
    let retired = gc.scheduling_statistics();
    assert_eq!(retired.live_bytes, 0);
    assert_eq!(retired.headroom_bytes, initial.headroom_bytes);
}

fn addr_to_i64(addr: usize) -> i64 {
    i64::try_from(addr).expect("arena address fits in i64")
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn from_raw_rooted_and_is_young_allocation_reject_crafted_addresses() -> Result<()> {
    type WideInline = ((u64, u64, u64), (u64, u64, u64));

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(2)
            .build(),
    );
    let expected: WideInline = (
        (0xDEAD_BEEFu64, 0xCAFE_BABEu64, 0x1111_2222u64),
        (0x3333_4444u64, 0x5555_6666u64, 0x7777_8888u64),
    );
    let live = Gc::new(&gc, expected).into_rooted();
    let payload_addr = live.as_ptr() as usize;
    let payload_i64 = live.as_ptr_i64();

    // Valid address succeeds and starts young.
    assert!(gc.is_young_allocation(payload_addr));
    let recovered = Gc::<WideInline>::from_raw_rooted(&gc, payload_i64)?;
    assert_eq!(*recovered, expected);
    drop(recovered);

    // Unaligned addresses inside the same active block MUST be rejected.
    for delta in [1usize, 2, 4, 8, 12, 15] {
        let delta_i64 = addr_to_i64(delta);
        assert!(Gc::<WideInline>::from_raw_rooted(&gc, payload_i64 + delta_i64).is_err());
        assert!(!gc.is_young_allocation(payload_addr + delta));
    }

    // 16-byte aligned interior non-object-start addresses (middle of inline payload) MUST be rejected.
    assert!(Gc::<WideInline>::from_raw_rooted(&gc, payload_i64 + 16).is_err());
    assert!(Gc::<WideInline>::from_raw_rooted(&gc, payload_i64 + 32).is_err());
    assert!(!gc.is_young_allocation(payload_addr + 16));

    // BlockHeader metadata region (`block_base + 16`) MUST be rejected.
    let block_base = payload_addr & !crate::arena::BLOCK_MASK;
    let header_region_addr = addr_to_i64(block_base + crate::header::HEADER_SIZE);
    assert!(Gc::<WideInline>::from_raw_rooted(&gc, header_region_addr).is_err());
    assert!(!gc.is_young_allocation(block_base + crate::header::HEADER_SIZE));

    // Uninitialized arena block beyond `initialized_blocks` watermark MUST be rejected.
    let (arena_base, arena_end) = gc.arena_address_range();
    if arena_end > arena_base + BLOCK_SIZE * 16 {
        let uninit_addr =
            arena_end - BLOCK_SIZE + crate::arena::BLOCK_HEADER_SIZE + crate::header::HEADER_SIZE;
        let uninit_i64 = addr_to_i64(uninit_addr);
        assert!(Gc::<WideInline>::from_raw_rooted(&gc, uninit_i64).is_err());
        assert!(!gc.is_young_allocation(uninit_addr));
    }

    // Promote `live` and confirm `is_young_allocation` flips to `false`.
    for _ in 0..2 {
        gc.collect_young();
        while !gc.step() {}
    }
    assert!(!gc.is_young_allocation(payload_addr));

    // Drop and sweep: reclaimed object and reclaimed free block MUST be rejected.
    drop(live);
    gc.collect_full()?;
    assert!(Gc::<WideInline>::from_raw_rooted(&gc, payload_i64).is_err());
    assert!(!gc.is_young_allocation(payload_addr));
    Ok(())
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn doomed_objects_cannot_be_recovered_during_sweeping_stage() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let survivor = Gc::new(&gc, 111u64).into_rooted();
    let survivor_handle = survivor.as_handle_i64();
    let survivor_raw = survivor.as_ptr_i64();

    let doomed = Gc::new(&gc, 222u64).into_rooted();
    let doomed_handle = doomed.as_handle_i64();
    let doomed_raw = doomed.as_ptr_i64();
    let mut doomed_edge = doomed.clone();
    // SAFETY: test inspects edge recovery failure while object is doomed during Sweeping.
    unsafe {
        doomed_edge.unroot();
    }
    drop(doomed);

    gc.retire_idle_and_self_tlabs();
    let cycle_id = {
        let mut cycle = lock(&gc.cycle);
        gc.begin_cycle_locked(
            &mut cycle,
            CollectionKind::Full,
            CycleTriggerReason::Explicit,
        );
        cycle.stage = CycleStage::RefProcess;
        cycle.cycle_id
    };
    // Mark ONLY `survivor`, leave `doomed` unmarked, then close mark barriers into Sweeping!
    gc.enqueue_mark_root(survivor.header_ptr());
    assert!(gc.close_mark_barriers(CollectionKind::Full, cycle_id));

    // `doomed` is still in `handle_index` and `obj_start_bitmap` before sweep runs,
    // yet all recovery paths MUST reject it!
    assert!(Gc::<u64>::from_handle_rooted(&gc, doomed_handle).is_err());
    assert!(Gc::<u64>::from_raw_rooted(&gc, doomed_raw).is_err());
    assert!(doomed_edge.try_rooted_clone().is_err());

    // `survivor` WAS marked, so recovery succeeds even during Sweeping.
    assert_eq!(*Gc::<u64>::from_handle_rooted(&gc, survivor_handle)?, 111);
    assert_eq!(*Gc::<u64>::from_raw_rooted(&gc, survivor_raw)?, 111);

    // Finish sweeping cleanly.
    lock(&gc.cycle).stage = CycleStage::Sweeping;
    while lock(&gc.cycle).stage != CycleStage::Idle {
        gc.step();
    }
    assert_eq!(*survivor, 111);
    assert!(Gc::<u64>::from_handle_rooted(&gc, doomed_handle).is_err());
    Ok(())
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn ref_process_drains_upgraded_weak_referent_transitive_children_before_clearing() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let leaf = Gc::new(&gc, 9876u64).into_rooted();
    let weak_leaf = crate::GcWeak::new(&leaf, ReferenceKind::Weak, 0);
    let child = Gc::new(&gc, vec![leaf]).into_rooted();
    let parent = Gc::new(&gc, vec![child]).into_rooted();
    let weak_parent = crate::GcWeak::new(&parent, ReferenceKind::Weak, 0);
    drop(parent);

    gc.retire_idle_and_self_tlabs();
    let cycle_id = {
        let mut cycle = lock(&gc.cycle);
        gc.begin_cycle_locked(
            &mut cycle,
            CollectionKind::Full,
            CycleTriggerReason::Explicit,
        );
        cycle.stage = CycleStage::RefProcess;
        cycle.cycle_id
    };

    // Simulate `weak_parent.upgrade()` firing right before `execute_ref_process`:
    // `parent` is shaded and pushed to `mark_queue`, while `child` and `leaf` are NOT yet marked.
    let upgraded_parent = weak_parent.upgrade().expect("parent upgrade before clear");

    // `execute_ref_process` MUST drain `mark_queue` (tracing `child` and `leaf`) under
    // `reference_lock` BEFORE clearing Soft/Weak references, so `weak_leaf` is NOT cleared!
    gc.execute_ref_process(CollectionKind::Full, cycle_id);

    assert!(
        !weak_leaf.is_cleared(),
        "transitive child of upgraded weak referent must not be cleared"
    );
    let upgraded_leaf = weak_leaf.upgrade().expect("leaf remains upgradeable");
    assert_eq!(*upgraded_leaf, 9876);

    while lock(&gc.cycle).stage != CycleStage::Idle {
        gc.step();
    }
    assert_eq!(
        **upgraded_parent
            .first()
            .expect("child")
            .first()
            .expect("leaf"),
        9876
    );
    drop((upgraded_leaf, upgraded_parent));
    gc.collect_full()?;
    assert!(weak_parent.is_cleared());
    assert!(weak_leaf.is_cleared());
    Ok(())
}

#[test]
#[cfg(all(not(target_family = "wasm"), not(miri)))]
fn ref_process_prunes_foreign_slots_and_flat_refs_after_closing_mark_barriers() {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let owner = Gc::new(&gc, 55u64).into_rooted();
    let owner_hdr = owner.header_ptr();
    let foreign_payload: Arc<dyn std::any::Any + Send + Sync> = Arc::new(0xCAFE_BABEu64);
    gc.set_foreign_slot(owner_hdr, 16, Arc::clone(&foreign_payload));
    gc.register_flat_reference(owner_hdr);

    gc.retire_idle_and_self_tlabs();
    let cycle_id = {
        let mut cycle = lock(&gc.cycle);
        gc.begin_cycle_locked(
            &mut cycle,
            CollectionKind::Full,
            CycleTriggerReason::Explicit,
        );
        cycle.stage = CycleStage::RefProcess;
        cycle.cycle_id
    };
    // Hold an open mark barrier across `execute_ref_process`, then shade `owner` late
    // right before releasing the barrier.
    let barrier = gc.begin_mark_barrier().expect("mark barriers open");
    thread::scope(|scope| {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let collector = &gc;
        scope.spawn(move || {
            collector.execute_ref_process(CollectionKind::Full, cycle_id);
            done_tx.send(()).expect("receiver live");
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "execute_ref_process must wait for close_mark_barriers"
        );
        gc.enqueue_mark_root(owner_hdr);
        drop(barrier);
        done_rx.recv().expect("ref process finishes");
    });

    // Because Step 5 runs AFTER `close_mark_barriers`, neither `foreign_slots` nor `flat_refs`
    // pruned the late-shaded surviving owner!
    assert!(
        gc.get_foreign_slot(owner_hdr, 16).is_some(),
        "late-shaded surviving object must not be pruned from foreign_slots"
    );
    assert!(
        lock(&gc.flat_refs).iter().any(|entry| entry.0 == owner_hdr),
        "late-shaded surviving object must not be pruned from flat_refs"
    );

    while lock(&gc.cycle).stage != CycleStage::Idle {
        gc.step();
    }
    gc.clear_foreign_slot(owner_hdr, 16);
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn handle_reclaim_hook_invoked_on_sweep() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let reclaimed = Arc::new(Mutex::new(Vec::new()));
    let reclaimed_clone = reclaimed.clone();
    gc.register_handle_reclaim_hook(Arc::new(move |id| {
        lock(&reclaimed_clone).push(id);
    }));

    let first = Gc::new(&gc, 123u64).into_rooted();
    let second = Gc::new(&gc, 456u64).into_rooted();
    let first_id = first.as_handle_i64();
    let second_id = second.as_handle_i64();
    drop(first);

    gc.collect_full()?;
    {
        let ids = lock(&reclaimed);
        assert!(ids.contains(&first_id), "swept handle must trigger hook");
        assert!(
            !ids.contains(&second_id),
            "live handle must not trigger hook"
        );
    }

    drop(second);
    gc.collect_full()?;
    assert!(lock(&reclaimed).contains(&second_id));
    Ok(())
}

#[test]
fn initial_heap_bytes_config_and_pacing_floor() {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(64 * 1024 * 1024)
            .initial_heap_bytes(16 * 1024 * 1024)
            .build(),
    );
    assert_eq!(gc.max_heap_bytes(), 64 * 1024 * 1024);
    assert_eq!(gc.initial_heap_bytes(), 16 * 1024 * 1024);
    // Initial heap hint must not eagerly commit physical blocks at startup.
    assert!(gc.arena().committed_blocks() <= 2);
}

#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn unbounded_heap_slab_overflow_cards_promotion_and_sweep() -> Result<()> {
    use crate::arena::BLOCK_SIZE;
    use crate::sync::RwLock;

    struct InlineSlabPayload {
        _pad: [u8; 8 * 1024],
        child: Option<Gc<u64>>,
    }

    // SAFETY: `InlineSlabPayload` traces, unroots, and re-roots its only GC-managed field (`child`).
    unsafe impl Trace for InlineSlabPayload {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }

        unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
            // SAFETY: forwarded to `child` under the same live traced parent `owner`.
            unsafe {
                self.child.unroot(owner);
            }
        }

        fn root(&mut self) {
            self.child.root();
        }
    }

    // Bounded heap up to 4 GiB keeps the branchless contiguous JIT card-mark contract.
    let bounded = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(16 * 1024 * 1024)
            .build(),
    );
    assert!(bounded.arena().is_always_contiguous());

    // Unbounded heap uses a tiny 2-block (128 KiB) contiguous reservation in this test so we
    // overflow into 64 KiB slab blocks with inline cards without allocating 2 GiB of RAM.
    let gc = GarbageCollector::with_config_and_reserved_bytes(
        Configuration::builder()
            .max_heap_bytes(usize::MAX)
            .allocation_threshold(usize::MAX)
            .promotion_age(1)
            .build(),
        2 * BLOCK_SIZE,
    );
    assert!(!gc.arena().is_always_contiguous());

    // Fill the 2 contiguous blocks and spill into multiple overflow slab blocks (~8 KiB inline each).
    let mut holders = Vec::new();
    let mut overflow_holder = None;
    for _ in 0..48 {
        let cell = Gc::new(
            &gc,
            RwLock::new(InlineSlabPayload {
                _pad: [0u8; 8 * 1024],
                child: None,
            }),
        )
        .into_rooted();
        let addr = cell.header_ptr() as usize;
        if !gc.arena().contains_contiguous(addr) && overflow_holder.is_none() {
            overflow_holder = Some(cell.rooted_clone());
        }
        holders.push(cell);
    }
    let overflow_holder =
        overflow_holder.expect("unbounded heap must allocate overflow slab blocks past VA cap");
    assert!(gc.arena().is_active_header(overflow_holder.header_ptr()));
    assert_eq!(
        gc.arena().header_from_payload_addr(
            ObjectHeader::payload_ptr(overflow_holder.header_ptr()) as usize
        ),
        Some(overflow_holder.header_ptr())
    );

    // Promote the overflow slab block to GEN_OLD via a young collection.
    gc.retire_idle_and_self_tlabs();
    gc.run_collection_to_completion(CollectionKind::Young)?;
    gc.run_collection_to_completion(CollectionKind::Young)?;

    // Store a brand-new GEN_YOUNG child into the GEN_OLD overflow slab holder (inline card barrier!).
    let young_child = Gc::new(&gc, 0xCAFE_BABEu64).into_rooted();
    let young_weak = crate::GcWeak::new(&young_child, ReferenceKind::Weak, 0);
    {
        let mut guard = overflow_holder.write();
        guard.child = Some(Gc::clone(&young_child));
    }
    drop(young_child);

    // Young GC must scan the overflow slab's inline dirty card and keep `young_child` alive!
    gc.run_collection_to_completion(CollectionKind::Young)?;
    assert!(
        young_weak.upgrade().is_some(),
        "young object referenced from OLD overflow slab block must survive minor GC"
    );
    assert_eq!(
        overflow_holder.read().child.as_ref().map(|child| **child),
        Some(0xCAFE_BABE)
    );

    // Drop all roots and run Full GC; overflow slabs must be cleanly swept and reclaimed.
    let blocks_before = gc.arena().committed_blocks();
    drop(overflow_holder);
    drop(holders);
    gc.collect_full()?;
    assert!(young_weak.is_cleared());
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert!(gc.arena().committed_blocks() < blocks_before);
    Ok(())
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn pretenured_los_is_published_after_initialization_and_reclaimed_on_full_gc() -> Result<()> {
    use crate::header::{HEADER_SIZE, OLD_BIT, TYPE_ID_BYTE_ARRAY};

    // The over-aligned case forces external storage even on contiguous-arena platforms.
    for alignment in [HEADER_SIZE, 64] {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .allocation_threshold(usize::MAX)
                .full_collection_interval(usize::MAX)
                .verify_heap(true)
                .build(),
        );
        let size = 32 * 1024;
        let payload_len = u32::try_from(size - HEADER_SIZE).unwrap_or(u32::MAX);
        gc.reserve_managed_bytes(size)?;
        let allocation = gc
            .arena
            .reserve_large_in_generation(size, alignment, size, 0, 0, GEN_OLD)?;
        let header = allocation.header;
        assert!(!gc.arena.is_active_header(header));
        if alignment > HEADER_SIZE {
            assert!(allocation.is_external());
        }
        // SAFETY: the allocating mutator exclusively owns this fresh LOS header.
        unsafe {
            (*header).init(
                gc.current_alloc_mark_word() | allocation.header_flags() | OLD_BIT,
                TYPE_ID_BYTE_ARRAY,
                payload_len,
            );
            assert!((*header).is_old());
            assert_eq!((*header).is_external_los(), allocation.is_external());
        }
        assert!(
            gc.arena
                .with_validated_header(header as usize, |_| Some(()))
                .is_none()
        );
        allocation.publish();
        assert!(gc.arena.is_active_header(header));
        let root = gc.insert_global_root(header);
        gc.live_objects.fetch_add(1, Ordering::Relaxed);
        gc.old_gen_bytes.fetch_add(size, Ordering::Relaxed);
        gc.verify_heap()?;

        // A young collection must skip this pretenured object after its root is removed.
        gc.unroot_flat_header(root, header);
        gc.run_collection_to_completion(CollectionKind::Young)?;
        assert_eq!(gc.statistics()?.live_objects, 1);

        gc.collect_full()?;
        gc.verify_heap()?;
        assert_eq!(gc.statistics()?.live_objects, 0);
    }
    Ok(())
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn soft_reference_cleared_before_oom_on_single_oversized_allocation() -> Result<()> {
    use crate::header::TYPE_ID_BYTE_ARRAY;
    use std::task::{Context, Poll, Waker};

    const LIMIT: usize = 2 * 1024 * 1024;
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(LIMIT)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .build(),
    );

    // 1. Sync `make_room(2 * LIMIT)`: both GcWeak(Soft) and FlatWeak(Soft) must be cleared
    //    even while their referents were freshly allocated in the caller's active TLAB.
    let gc_obj = Gc::new(&gc, vec![0xAAu8; 64]).into_rooted();
    let gc_soft = crate::GcWeak::new(&gc_obj, ReferenceKind::Soft, 0);
    let (flat_hdr, flat_root) = gc.alloc_flat_zeroed_rooted(64, TYPE_ID_BYTE_ARRAY, 48, 0)?;
    // SAFETY: `flat_hdr` is currently rooted by `flat_root`.
    let flat_soft =
        unsafe { crate::FlatWeak::new(Arc::downgrade(&gc), flat_hdr, ReferenceKind::Soft) };
    drop(gc_obj);
    gc.unroot_flat_header(flat_root, flat_hdr);

    assert!(matches!(gc.make_room(2 * LIMIT), Err(Error::OutOfMemory)));
    assert!(
        gc_soft.is_cleared(),
        "sync oversized OOM must clear GcWeak SoftReferences before failing"
    );
    assert!(
        flat_soft.is_cleared(),
        "sync oversized OOM must clear FlatWeak SoftReferences before failing"
    );

    // 2. Async `make_room_async(2 * LIMIT)`: same guarantee on the async allocation path.
    let gc_obj2 = Gc::new(&gc, vec![0xBBu8; 64]).into_rooted();
    let gc_soft2 = crate::GcWeak::new(&gc_obj2, ReferenceKind::Soft, 0);
    let (flat_hdr2, flat_root2) = gc.alloc_flat_zeroed_rooted(64, TYPE_ID_BYTE_ARRAY, 48, 0)?;
    // SAFETY: `flat_hdr2` is currently rooted by `flat_root2`.
    let flat_soft2 =
        unsafe { crate::FlatWeak::new(Arc::downgrade(&gc), flat_hdr2, ReferenceKind::Soft) };
    drop(gc_obj2);
    gc.unroot_flat_header(flat_root2, flat_hdr2);

    let mut fut = std::pin::pin!(gc.make_room_async(2 * LIMIT));
    let mut cx = Context::from_waker(Waker::noop());
    let async_res = loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(res) => break res,
            Poll::Pending => {
                let _ = gc.step();
                #[cfg(not(target_family = "wasm"))]
                thread::yield_now();
            }
        }
    };
    assert!(matches!(async_res, Err(Error::OutOfMemory)));
    assert!(
        gc_soft2.is_cleared(),
        "async oversized OOM must clear GcWeak SoftReferences before failing"
    );
    assert!(
        flat_soft2.is_cleared(),
        "async oversized OOM must clear FlatWeak SoftReferences before failing"
    );
    Ok(())
}

#[test]
#[expect(clippy::panic_in_result_fn, reason = "regression test assertions")]
fn flat_weak_phantom_survives_finalization_and_identity_checks_do_not_resurrect() -> Result<()> {
    use crate::header::TYPE_ID_BYTE_ARRAY;

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .build(),
    );

    let (h1, r1) = gc.alloc_flat_zeroed_rooted(64, TYPE_ID_BYTE_ARRAY, 48, 0)?;
    let (h2, r2) = gc.alloc_flat_zeroed_rooted(64, TYPE_ID_BYTE_ARRAY, 48, 0)?;

    // SAFETY: `h1` and `h2` are currently rooted by `r1` and `r2`.
    let (weak_ref, final_ref, jweak_a, jweak_b, jweak_other) = unsafe {
        (
            crate::FlatWeak::new(Arc::downgrade(&gc), h1, ReferenceKind::Weak),
            crate::FlatWeak::new(Arc::downgrade(&gc), h1, ReferenceKind::Final),
            crate::FlatWeak::new(Arc::downgrade(&gc), h1, ReferenceKind::Phantom),
            crate::FlatWeak::new(Arc::downgrade(&gc), h1, ReferenceKind::Phantom),
            crate::FlatWeak::new(Arc::downgrade(&gc), h2, ReferenceKind::Phantom),
        )
    };

    assert!(!jweak_a.is_cleared());
    assert!(jweak_a.refers_to(h1));
    assert!(!jweak_a.refers_to(h2));
    assert!(!jweak_a.refers_to(std::ptr::null_mut()));
    assert!(jweak_a.same_target(&jweak_b));
    assert!(!jweak_a.same_target(&jweak_other));

    // Drop the strong root to `h1` while `final_ref` still holds it finalizer-reachable.
    // `Weak` must clear in Step 1, while `Phantom` (`jweak`) must survive finalization in Step 4.
    gc.unroot_flat_header(r1, h1);
    gc.retire_idle_and_self_tlabs();
    gc.collect_full()?;
    assert!(
        weak_ref.is_cleared(),
        "ReferenceKind::Weak must clear before finalization"
    );
    assert!(
        !jweak_a.is_cleared(),
        "ReferenceKind::Phantom (jweak) must stay alive while finalizer-reachable"
    );
    if let Some((upgraded_gc, upgraded_hdr, upgraded_slot)) = jweak_a.upgrade_rooted() {
        assert_eq!(upgraded_hdr, h1);
        upgraded_gc.unroot_flat_header(upgraded_slot, upgraded_hdr);
    } else {
        panic!("jweak must remain upgradeable while finalizer-reachable");
    }

    // Now clear the finalizer reference and drop the strong root to `h2`, start a full cycle
    // so SATB marking is active, and invoke non-resurrecting identity probes on both objects.
    final_ref.clear();
    gc.unroot_flat_header(r2, h2);
    gc.retire_idle_and_self_tlabs();

    {
        let mut cycle = lock(&gc.cycle);
        gc.begin_cycle_locked(
            &mut cycle,
            CollectionKind::Full,
            CycleTriggerReason::Explicit,
        );
    }
    while lock(&gc.cycle).stage != CycleStage::Marking {
        gc.step();
    }
    assert!(
        gc.satb_is_active(),
        "SATB marking must be active during Marking stage"
    );

    // Non-resurrecting identity checks during concurrent marking must NOT shade/resurrect referents.
    assert!(!jweak_a.is_cleared());
    assert!(jweak_a.refers_to(h1));
    assert!(jweak_a.same_target(&jweak_b));
    assert!(!jweak_a.same_target(&jweak_other));

    // Finish the cycle; both unreachable objects must be cleared and reclaimed.
    while lock(&gc.cycle).stage != CycleStage::Idle {
        gc.step();
    }
    assert!(
        jweak_a.is_cleared(),
        "is_cleared/refers_to/same_target during active SATB must not resurrect h1"
    );
    assert!(jweak_b.is_cleared());
    assert!(
        jweak_other.is_cleared(),
        "same_target during active SATB must not resurrect h2"
    );
    assert!(jweak_a.upgrade_rooted().is_none());
    assert!(jweak_a.refers_to(std::ptr::null_mut()));
    assert!(jweak_a.same_target(&jweak_b));
    assert!(jweak_a.same_target(&jweak_other));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn fence_handshake_runs_hooks_without_scanning_roots_in_idle() {
    use std::sync::atomic::AtomicUsize;

    fn on_sp(ctx: *mut ()) {
        // SAFETY: `hook_hits` stays alive on the test stack until after the worker joins.
        unsafe { &*ctx.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
    }
    #[derive(Clone, Copy)]
    struct SendPtr(*mut ());
    // SAFETY: The target `AtomicUsize` stays alive until after `worker.join()`.
    unsafe impl Send for SendPtr {}
    fn on_det(_: *mut ()) {}

    let gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());
    let ctx = gc.register_context();
    let root_scans = Arc::new(AtomicUsize::new(0));
    let root_scans_clone = Arc::clone(&root_scans);
    *ctx.slot()
        .frame_root_scanner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move |_visitor| {
        root_scans_clone.fetch_add(1, Ordering::Relaxed);
    }));

    let hook_hits = Arc::new(AtomicUsize::new(0));
    let hook_hits_ptr = SendPtr(Arc::as_ptr(&hook_hits).cast_mut().cast::<()>());
    let ready = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let ready_worker = Arc::clone(&ready);
    let stop_worker = Arc::clone(&stop);

    let worker = thread::spawn(move || {
        let hook_hits_ptr = hook_hits_ptr;
        ctx.with(|| {
            // SAFETY: `hook_hits_ptr` remains valid until after `worker.join()`.
            let _guard = unsafe {
                crate::handshake::SafepointHookGuard::push(on_sp, on_det, hook_hits_ptr.0)
            };
            ready_worker.store(true, Ordering::Release);
            while !stop_worker.load(Ordering::Acquire) {
                ctx.poll_safepoint_if_needed();
                thread::yield_now();
            }
        });
    });

    while !ready.load(Ordering::Acquire) {
        thread::yield_now();
    }
    gc.execute_fence_handshake();
    stop.store(true, Ordering::Release);
    worker.join().expect("worker joined");

    assert!(
        hook_hits.load(Ordering::Relaxed) >= 1,
        "fence handshake must invoke thread-local safepoint hooks"
    );
    assert_eq!(
        root_scans.load(Ordering::Relaxed),
        0,
        "fence handshake must NOT scan mutator roots during Idle"
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn revoke_biased_lock_handles_unheld_inflated_and_aba() {
    use crate::FlatObjectKind;
    use crate::header::{
        BIAS_OWNER_MASK, BIAS_OWNER_SHIFT, HASH_BIT, INFLATED_LOCK_BIT, LOCK_MASK,
        THIN_CONTENDED_BITS, THIN_LOCK_BIT,
    };

    fn inflate_if_contended(ptr: *mut ()) {
        let h = ptr.cast::<ObjectHeader>();
        // SAFETY: `h` stays rooted on the main thread until after `worker.join()`.
        let mw = unsafe { &(*h).mark_word };
        let mut word = mw.load(Ordering::Acquire);
        if (word & LOCK_MASK) == THIN_CONTENDED_BITS {
            loop {
                let next = (word & !(LOCK_MASK | BIAS_OWNER_MASK)) | INFLATED_LOCK_BIT;
                match mw.compare_exchange_weak(word, next, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => break,
                    Err(obs) => word = obs,
                }
            }
        }
    }
    #[derive(Clone, Copy)]
    struct SendPtr(*mut ());
    // SAFETY: `hdr` stays rooted on the main thread until after `worker.join()`.
    unsafe impl Send for SendPtr {}
    fn noop_det(_: *mut ()) {}

    let gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());
    let tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 24,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 1,
        klass_owner: None,
    });
    let (hdr, slot) = gc
        .alloc_flat_zeroed_rooted(24, tid, 0, 0)
        .expect("alloc instance");

    // 1. Unheld biased header with identity hash: revocation clears bias + lock bits, preserves hash.
    // SAFETY: `hdr` is rooted by `slot`.
    let id = unsafe { gc.flat_object_identity(hdr) };
    let owner7 = 7u64 << BIAS_OWNER_SHIFT;
    // SAFETY: `hdr` is rooted by `slot`.
    unsafe {
        (*hdr)
            .mark_word
            .fetch_or(owner7 | THIN_LOCK_BIT, Ordering::AcqRel);
        assert!(gc.revoke_biased_lock(hdr));
        assert!(!gc.revoke_biased_lock(hdr));
        let after = (*hdr).mark_word.load(Ordering::Acquire);
        assert_eq!(after & (LOCK_MASK | BIAS_OWNER_MASK), 0);
        assert_ne!(after & HASH_BIT, 0);
        assert_eq!(gc.flat_object_identity(hdr), id);
    }

    // 2. When a concurrent safepoint hook inflates a held biased lock (`11 -> 10` with owner cleared),
    //    `revoke_biased_lock` preserves `INFLATED_LOCK_BIT` instead of clearing to `00`.
    let ctx = gc.register_context();
    let ready = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let ready_w = Arc::clone(&ready);
    let stop_w = Arc::clone(&stop);
    let hdr_ptr = SendPtr(hdr.cast::<()>());

    // SAFETY: `hdr` is rooted by `slot`.
    unsafe {
        (*hdr)
            .mark_word
            .fetch_or(owner7 | THIN_LOCK_BIT, Ordering::AcqRel);
    }
    let worker = thread::spawn(move || {
        let hdr_ptr = hdr_ptr;
        ctx.with(|| {
            // SAFETY: `hdr_ptr` stays valid until after `worker.join()`.
            let _hook = unsafe {
                crate::handshake::SafepointHookGuard::push(
                    inflate_if_contended,
                    noop_det,
                    hdr_ptr.0,
                )
            };
            ready_w.store(true, Ordering::Release);
            while !stop_w.load(Ordering::Acquire) {
                ctx.poll_safepoint_if_needed();
                thread::yield_now();
            }
        });
    });
    while !ready.load(Ordering::Acquire) {
        thread::yield_now();
    }
    // SAFETY: `hdr` is rooted by `slot`.
    unsafe {
        assert!(gc.revoke_biased_lock(hdr));
        let after = (*hdr).mark_word.load(Ordering::Acquire);
        assert_eq!(after & LOCK_MASK, INFLATED_LOCK_BIT);
        assert_eq!(after & BIAS_OWNER_MASK, 0);
    }
    stop.store(true, Ordering::Release);
    worker.join().expect("worker joined");

    gc.unroot_flat_header(slot, hdr);
}

#[test]
fn alloc_flat_clone_try_fast_copies_short_arrays_instances_and_rejects_refs() {
    use crate::header::{HEADER_SIZE, IS_REFERENCE_BIT, TYPE_ID_BYTE_ARRAY};
    use crate::{FlatObjectKind, HeapRef};

    let gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());

    // 1. Short primitive array (< 8 bytes payload) preserves every byte cleanly.
    let (arr_hdr, arr_slot) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE + 3, TYPE_ID_BYTE_ARRAY, 3, 0)
        .expect("alloc byte array");
    // SAFETY: `arr_hdr` is rooted and has 3 payload bytes.
    unsafe {
        let p = ObjectHeader::payload_ptr(arr_hdr);
        *p = 0x11;
        *p.add(1) = 0x22;
        *p.add(2) = 0x33;
    }
    // SAFETY: `arr_hdr` is rooted.
    let (arr_clone, arr_clone_slot) =
        unsafe { gc.alloc_flat_clone_try_fast(HeapRef(arr_hdr)) }.expect("clone byte array");
    // SAFETY: `arr_clone` is rooted.
    unsafe {
        let p = ObjectHeader::payload_ptr(arr_clone);
        assert_eq!([*p, *p.add(1), *p.add(2)], [0x11, 0x22, 0x33]);
    }

    // 2. Instance with both primitive and reference fields preserves references and primitives.
    let ref_off = u32::try_from(HEADER_SIZE).expect("header size fits u32");
    let prim_off =
        u32::try_from(HEADER_SIZE + size_of::<*mut ObjectHeader>()).expect("offset fits u32");
    let inst_size = (prim_off as usize) + 8;
    let inst_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(inst_size).expect("instance size fits u32"),
        ref_offsets: Box::new([ref_off]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 42,
        klass_owner: None,
    });
    let (inst_hdr, inst_slot) = gc
        .alloc_flat_zeroed_rooted(inst_size, inst_tid, 0, 0)
        .expect("alloc instance");
    // SAFETY: `inst_hdr` is rooted and field offsets are within `inst_size`.
    unsafe {
        let base = inst_hdr.cast::<u8>();
        base.add(ref_off as usize)
            .cast::<*mut ObjectHeader>()
            .write(arr_hdr);
        base.add(prim_off as usize)
            .cast::<u64>()
            .write(0xDEAD_BEEF_CAFE_BABE);
    }
    // SAFETY: `inst_hdr` is rooted.
    let (inst_clone, inst_clone_slot) =
        unsafe { gc.alloc_flat_clone_try_fast(HeapRef(inst_hdr)) }.expect("clone instance");
    // SAFETY: `inst_clone` is rooted.
    unsafe {
        let base = inst_clone.cast::<u8>();
        assert_eq!(
            base.add(ref_off as usize)
                .cast::<*mut ObjectHeader>()
                .read(),
            arr_hdr
        );
        assert_eq!(
            base.add(prim_off as usize).cast::<u64>().read(),
            0xDEAD_BEEF_CAFE_BABE
        );
    }

    // 3. `IS_REFERENCE_BIT` object is rejected by fast sync clone so async path registers it.
    let (ref_hdr, ref_slot) = gc
        .alloc_flat_zeroed_rooted(inst_size, inst_tid, 0, IS_REFERENCE_BIT)
        .expect("alloc reference subclass");
    // SAFETY: `ref_hdr` is rooted.
    assert!(unsafe { gc.alloc_flat_clone_try_fast(HeapRef(ref_hdr)) }.is_err());

    gc.unroot_flat_header(ref_slot, ref_hdr);
    gc.unroot_flat_header(inst_clone_slot, inst_clone);
    gc.unroot_flat_header(inst_slot, inst_hdr);
    gc.unroot_flat_header(arr_clone_slot, arr_clone);
    gc.unroot_flat_header(arr_slot, arr_hdr);
}

#[test]
fn collector_status_cloning_and_bias_revocation_edge_paths() {
    use crate::header::{
        BIAS_OWNER_MASK, BIAS_OWNER_SHIFT, HEADER_SIZE, LOCK_MASK, THIN_CONTENDED_BITS,
    };
    use crate::{FlatObjectKind, HeapRef};

    let gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());
    assert!(!gc.is_cycle_active());
    let base_bytes = gc.live_bytes();

    // 1. Zero-payload instance fast clone (`aligned_payload_len == 0`).
    let empty_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(HEADER_SIZE).expect("header size fits u32"),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 99,
        klass_owner: None,
    });
    let (empty_hdr, empty_slot) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE, empty_tid, 0, 0)
        .expect("alloc empty instance");
    assert!(gc.live_bytes() > base_bytes);
    // SAFETY: `empty_hdr` is rooted.
    let (empty_clone, empty_clone_slot) =
        unsafe { gc.alloc_flat_clone_try_fast(HeapRef(empty_hdr)) }.expect("clone empty instance");
    assert_ne!(empty_clone, empty_hdr);

    // 2. Reference array fast clone preserves every element pointer.
    let ref_arr_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::ReferenceArray,
        instance_size: u32::try_from(HEADER_SIZE).expect("header size fits u32"),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 100,
        klass_owner: None,
    });
    let ref_arr_bytes = HEADER_SIZE + 2 * size_of::<*mut ObjectHeader>();
    let (rarr_hdr, rarr_slot) = gc
        .alloc_flat_zeroed_rooted(ref_arr_bytes, ref_arr_tid, 2, 0)
        .expect("alloc ref array");
    // SAFETY: `rarr_hdr` is rooted with space for 2 reference slots.
    unsafe {
        let elems = ObjectHeader::payload_ptr(rarr_hdr).cast::<*mut ObjectHeader>();
        elems.write(empty_hdr);
        elems.add(1).write(std::ptr::null_mut());
    }
    // SAFETY: `rarr_hdr` is rooted.
    let (rarr_clone, rarr_clone_slot) =
        unsafe { gc.alloc_flat_clone_try_fast(HeapRef(rarr_hdr)) }.expect("clone ref array");
    // SAFETY: `rarr_clone` is rooted with 2 reference slots.
    unsafe {
        let elems = ObjectHeader::payload_ptr(rarr_clone).cast::<*mut ObjectHeader>();
        assert_eq!(elems.read(), empty_hdr);
        assert!(elems.add(1).read().is_null());
    }

    // 3. `revoke_biased_lock` fast-returns on unbiased headers and revokes `THIN_CONTENDED_BITS`.
    // SAFETY: `empty_hdr` is rooted.
    unsafe {
        assert!(!gc.revoke_biased_lock(empty_hdr));
        let biased_contended = (7u64 << BIAS_OWNER_SHIFT) | THIN_CONTENDED_BITS;
        (*empty_hdr)
            .mark_word
            .store(biased_contended, Ordering::Release);
        assert!(gc.revoke_biased_lock(empty_hdr));
        let after = (*empty_hdr).mark_word.load(Ordering::Acquire);
        assert_eq!(after & (LOCK_MASK | BIAS_OWNER_MASK), 0);
    }

    gc.unroot_flat_header(rarr_clone_slot, rarr_clone);
    gc.unroot_flat_header(rarr_slot, rarr_hdr);
    gc.unroot_flat_header(empty_clone_slot, empty_clone);
    gc.unroot_flat_header(empty_slot, empty_hdr);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises collector barrier and guard paths"
)]
fn collector_debug_context_ptrs_null_guards_and_barriers() {
    use crate::header::{HEADER_SIZE, IS_REFERENCE_BIT};
    use crate::{FlatObjectKind, HeapRef};

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .diagnostics(true)
            .full_collection_interval(1)
            .build(),
    );
    assert!(format!("{gc:?}").contains("GarbageCollector"));
    {
        let cycle = lock(&gc.cycle);
        assert!(format!("{cycle:?}").contains("CycleState"));
    }

    // Raw context pointer round-trips.
    let ctx_ptr = gc.as_context_ptr();
    // SAFETY: `ctx_ptr` points directly to `gc`.
    let from_raw = unsafe { GarbageCollector::from_raw_ptr(ctx_ptr) };
    assert!(std::ptr::eq(from_raw, Arc::as_ptr(&gc)));
    let holder: [*const GarbageCollector; 1] = [Arc::as_ptr(&gc)];
    // SAFETY: `holder` starts with a valid `*const GarbageCollector`.
    let from_ctx = unsafe { GarbageCollector::from_context_struct_ptr(holder.as_ptr().cast()) };
    assert!(std::ptr::eq(from_ctx, Arc::as_ptr(&gc)));

    // record_allocation, collect_old, request_collection, is_young_collection.
    gc.record_allocation(128);
    assert!(!gc.is_young_collection());
    gc.collect_old();
    gc.collect_full().expect("collect full");
    // Run two young collections with full_collection_interval = 1 to exercise FullInterval trigger.
    gc.collect_young();
    gc.collect_young();

    // Null guards across barriers, marking, and sweep.
    assert!(!gc.is_young_allocation(0));
    assert!(gc.lookup_flat_handle(0).is_none());
    assert!(!GarbageCollector::is_live_for_cycle_non_external(
        std::ptr::null_mut(),
        CollectionKind::Full,
        1
    ));
    assert!(!gc.is_live_for_cycle(std::ptr::null_mut(), CollectionKind::Full, 1));
    gc.mark_header(std::ptr::null_mut(), CollectionKind::Full, 1);
    gc.enqueue_mark_root(std::ptr::null_mut());
    gc.enqueue_mark_root_if_marking(std::ptr::null_mut());
    gc.mark_header_if_same_heap(std::ptr::null_mut(), &std::ptr::null());
    gc.enqueue_trace_children_if_active(std::ptr::null_mut());
    gc.destroy_dead_header(std::ptr::null_mut());
    gc.write_barrier_off_heap(std::ptr::null_mut(), std::ptr::null_mut());
    gc.mark_owner_card_dirty(std::ptr::null_mut());
    // SAFETY: null owner is explicitly handled as a no-op.
    unsafe {
        gc.mark_slot_card_dirty(std::ptr::null_mut(), 0);
    }
    gc.write_barrier_ref(HeapRef::NULL, 0, HeapRef::NULL);

    // remember, remove_root_by_id, remove_root.
    let obj = Gc::new(&gc, 123u32).into_rooted();
    gc.remember(&obj);
    let root_id = gc.add_root(&obj);
    gc.remove_root_by_id(root_id);
    // SAFETY: `&*obj` points to a managed `Gc<u32>` payload in `gc`.
    unsafe {
        gc.remove_root(&*obj);
    }

    // Fast alloc rejection paths (`IS_REFERENCE_BIT`, oversized `> MAX_IMMIX_OBJECT_SIZE`).
    let inst_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(HEADER_SIZE + size_of::<*mut ObjectHeader>()).expect("u32"),
        ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32")]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 201,
        klass_owner: None,
    });
    assert!(
        gc.try_alloc_flat_fast_unrooted(32, inst_tid, 0, IS_REFERENCE_BIT)
            .is_none()
    );
    assert!(
        gc.try_alloc_flat_fast_unrooted(crate::arena::MAX_IMMIX_OBJECT_SIZE + 64, inst_tid, 0, 0)
            .is_none()
    );

    // Unloadable type mirror shading while SATB is active.
    let (mirror_a, slot_a) = gc
        .alloc_flat_zeroed_rooted(32, inst_tid, 0, 0)
        .expect("mirror a");
    let (mirror_b, slot_b) = gc
        .alloc_flat_zeroed_rooted(32, inst_tid, 0, 0)
        .expect("mirror b");
    gc.types()
        .set_unloadable_mirrors(inst_tid, mirror_a, mirror_b);
    gc.request_collection(CollectionKind::Full);
    while !gc.satb_is_active() {
        if gc.step() {
            break;
        }
    }
    gc.shade_type_mirror_if_unloadable(inst_tid);
    // Clone a ref-containing instance during active marking to hit `mark_card_range_for_addr` + `enqueue_trace_children_if_active`.
    // SAFETY: `mirror_a` is rooted.
    let (cloned, cloned_slot) =
        unsafe { gc.alloc_flat_clone_try_fast(HeapRef(mirror_a)) }.expect("clone during mark");
    // Exercise `is_young_collection` during a Young cycle too.
    gc.collect_full().expect("finish full");

    // Exercise `is_young_collection` during a Young cycle (on a collector without full_collection_interval=1).
    let young_gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());
    let _live = Gc::new(&young_gc, 7u32);
    young_gc.request_collection(CollectionKind::Young);
    let mut saw_young = false;
    while !young_gc.step() {
        if young_gc.is_young_collection() {
            saw_young = true;
        }
    }
    assert!(saw_young);

    gc.unroot_flat_header(cloned_slot, cloned);
    gc.unroot_flat_header(slot_b, mirror_b);
    gc.unroot_flat_header(slot_a, mirror_a);

    // Worker panicked guards on collect_full and step.
    gc.worker_panicked.store(true, Ordering::Release);
    assert!(gc.collect_full().is_err());
    assert!(gc.step());
    gc.worker_panicked.store(false, Ordering::Release);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises incremental marking, LOS card scanning, and reference processing"
)]
fn collector_incremental_rust_marking_los_cards_and_reference_paths() {
    use crate::header::{HEADER_SIZE, IS_REFERENCE_BIT};
    use crate::{ClassUnloadingHook, FlatObjectKind, GcWeak, ReferenceKind, Trace, TraceProgress};
    use std::sync::atomic::{AtomicPtr, AtomicUsize};

    // Custom Trace type that yields `Continue` then `Busy` then `Complete` to exercise
    // every branch in `drain_mark_queue` and `trace_rust_work_step`.
    struct SteppedTrace {
        child: Gc<u32>,
        phase: AtomicUsize,
    }
    // SAFETY: traces `self.child` before returning `TraceProgress::Complete`.
    unsafe impl Trace for SteppedTrace {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }
        fn trace_step(
            &self,
            collector: &GarbageCollector,
            offset: usize,
            _budget: usize,
        ) -> TraceProgress {
            let p = self.phase.fetch_add(1, Ordering::Relaxed);
            if p == 0 && offset == 0 {
                TraceProgress::Continue(1)
            } else if p == 1 {
                TraceProgress::Busy
            } else {
                self.child.trace(collector);
                TraceProgress::Complete
            }
        }
    }

    // ClassUnloadingHook that discovers an object on the first pass.
    struct DiscoveryHook {
        discovered: AtomicPtr<ObjectHeader>,
    }
    impl ClassUnloadingHook for DiscoveryHook {
        fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
            let ptr = self.discovered.load(Ordering::Acquire);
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
            let ptr = self.discovered.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if ptr.is_null() {
                false
            } else {
                visit(ptr);
                true
            }
        }
        fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
    }

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .incremental_step_size(1)
            .build(),
    );

    let child = Gc::new(&gc, 555u32).into_rooted();
    let stepped = Gc::new(
        &gc,
        SteppedTrace {
            child: child.rooted_clone(),
            phase: AtomicUsize::new(0),
        },
    );
    let hook_target = Gc::new(&gc, 777u32);
    let hook = Arc::new(DiscoveryHook {
        discovered: AtomicPtr::new(hook_target.header_ptr()),
    });
    gc.register_class_unloading_hook(hook);

    // Also allocate a large flat reference array (Arena LOS) and promote it to OLD,
    // then store a YOUNG flat object inside it and run Young GC to exercise OLD LOS card scanning!
    let ref_arr_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::ReferenceArray,
        instance_size: u32::try_from(HEADER_SIZE).expect("u32"),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 301,
        klass_owner: None,
    });
    let los_elems = (crate::arena::MAX_IMMIX_OBJECT_SIZE / size_of::<*mut ObjectHeader>()) + 64;
    let los_bytes = HEADER_SIZE + los_elems * size_of::<*mut ObjectHeader>();
    let (los_arr, los_slot) = gc
        .alloc_flat_zeroed_rooted(
            los_bytes,
            ref_arr_tid,
            u32::try_from(los_elems).expect("u32"),
            0,
        )
        .expect("los ref array");

    // Promote `los_arr` and `stepped` to OLD via full GC + repeated young GCs.
    gc.collect_full().expect("full 1");
    for _ in 0..4 {
        gc.collect_young();
    }

    // Allocate a young child and write it into the OLD LOS array with the write barrier.
    let (young_elem, young_slot) = gc
        .alloc_flat_zeroed_rooted(32, crate::header::TYPE_ID_BYTE_ARRAY, 8, 0)
        .expect("young elem");
    // SAFETY: `los_arr` is rooted with `los_elems` reference slots.
    unsafe {
        let slot_ptr = ObjectHeader::payload_ptr(los_arr).cast::<AtomicPtr<ObjectHeader>>();
        (&*slot_ptr).store(young_elem, Ordering::Release);
        gc.write_barrier_ref(
            crate::HeapRef(los_arr),
            slot_ptr as usize,
            crate::HeapRef::NULL,
        );
    }
    // Unroot `young_elem` so it survives ONLY via the OLD Arena LOS card scan!
    gc.unroot_flat_header(young_slot, young_elem);
    gc.collect_young();
    assert!(gc.arena().is_active_header(young_elem));

    // Also test PhantomRetained weak reference + take_pending_reference empty & type mismatch!
    assert!(gc.take_pending_reference::<u32>().expect("empty").is_none());
    let phantom_owner = Gc::new(&gc, 99u32);
    let phantom_target = Gc::new(&gc, 88u64);
    let _phantom_weak = GcWeak::new(
        &phantom_target,
        ReferenceKind::PhantomRetained,
        phantom_owner.as_ptr() as usize,
    );
    drop(phantom_target);
    gc.collect_full().expect("phantom retained enqueue");
    assert!(gc.has_pending_references());
    // Polling with wrong type returns Err(InvalidPointer) and cleans up the pending entry.
    assert!(gc.take_pending_reference::<String>().is_err());

    // Flat reference with null referent + target_old skipped during Young GC.
    let weak_flat_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(HEADER_SIZE + size_of::<*mut ObjectHeader>()).expect("u32"),
        ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32")]),
        reference_kind: Some(ReferenceKind::Weak),
        referent_offset: u32::try_from(HEADER_SIZE).expect("u32"),
        klass_token: 302,
        klass_owner: None,
    });
    let (null_ref_obj, null_ref_slot) = gc
        .alloc_flat_zeroed_rooted(
            HEADER_SIZE + size_of::<*mut ObjectHeader>(),
            weak_flat_tid,
            0,
            IS_REFERENCE_BIT,
        )
        .expect("flat ref with null referent");
    let old_weak = GcWeak::new(&phantom_owner, ReferenceKind::Weak, 0);
    gc.collect_young();
    assert!(old_weak.upgrade().is_some());

    // Foreign slot empty fast-path & pruning on GC.
    assert!(gc.get_foreign_slot(std::ptr::null_mut(), 0).is_none());
    gc.clear_foreign_slot(std::ptr::null_mut(), 0);
    let (tmp_hdr, tmp_slot) = gc
        .alloc_flat_zeroed_rooted(32, crate::header::TYPE_ID_BYTE_ARRAY, 8, 0)
        .expect("tmp");
    gc.set_foreign_slot(tmp_hdr, 1, Arc::new(42u32));
    assert!(gc.get_foreign_slot(tmp_hdr, 1).is_some());
    gc.unroot_flat_header(tmp_slot, tmp_hdr);
    gc.collect_full().expect("prune dead foreign slot");
    assert!(gc.get_foreign_slot(tmp_hdr, 1).is_none());

    gc.unroot_flat_header(null_ref_slot, null_ref_obj);
    gc.unroot_flat_header(los_slot, los_arr);
    drop(phantom_owner);
    drop(hook_target);
    drop(stepped);
    drop(child);
    let _ = gc.collect_full();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers LOS flat/rust/external card scans, external LOS promotion/drop, and async flat OOM recovery"
)]
fn collector_los_flat_rust_and_external_card_scans_and_async_flat_oom() {
    use crate::arena::{GEN_YOUNG, MAX_IMMIX_OBJECT_SIZE};
    use crate::header::HEADER_SIZE;
    use crate::{FlatObjectKind, HeapRef, Trace};
    use std::sync::atomic::AtomicPtr;

    struct BigRustLos {
        child: crate::cell::RwLock<Option<Gc<u32>>>,
        _pad: [u8; 20_480],
    }
    // SAFETY: traces `self.child`.
    unsafe impl Trace for BigRustLos {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }
    }

    let gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());

    // 1. Large flat Instance (Arena LOS, non-ReferenceArray) with 1 ref field.
    let big_inst_size = MAX_IMMIX_OBJECT_SIZE + 64;
    let big_inst_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(big_inst_size).expect("u32"),
        ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32")]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 401,
        klass_owner: None,
    });
    let (arena_flat_los, arena_flat_slot) = gc
        .alloc_flat_zeroed_rooted(big_inst_size, big_inst_tid, 0, 0)
        .expect("arena flat los instance");

    // 2. Large Rust object (Arena LOS) holding an RwLock<Option<Gc<u32>>>.
    let big_rust = Gc::new(
        &gc,
        BigRustLos {
            child: crate::cell::RwLock::new(None),
            _pad: [0u8; 20_480],
        },
    );

    // 3. External LOS flat Instance (alignment = 64 forces ExternalLos) starting in GEN_YOUNG
    //    so sweep promotes it to GEN_OLD (`sweep.rs` lines 528-548) and then Young GC scans its dirty card (`marking.rs` lines 520-532).
    let ext_alloc = gc
        .arena
        .reserve_large_in_generation(big_inst_size, 64, big_inst_size, 0, 0, GEN_YOUNG)
        .expect("ext los flat");
    assert!(ext_alloc.is_external());
    let ext_flat_los = ext_alloc.header;
    // SAFETY: freshly reserved external LOS header.
    unsafe {
        (*ext_flat_los).init(
            gc.current_alloc_mark_word() | ext_alloc.header_flags(),
            big_inst_tid,
            0,
        );
    }
    ext_alloc.publish();
    let ext_flat_slot = gc.insert_global_root(ext_flat_los);
    gc.live_objects.fetch_add(1, Ordering::Relaxed);
    gc.managed_bytes.fetch_add(big_inst_size, Ordering::Relaxed);

    // Promote all three LOS objects to GEN_OLD across Young collections.
    for _ in 0..4 {
        gc.collect_young();
    }

    // Store fresh YOUNG objects into all three OLD LOS objects with write barriers.
    let (y1, y1_slot) = gc
        .alloc_flat_zeroed_rooted(32, crate::header::TYPE_ID_BYTE_ARRAY, 8, 0)
        .expect("y1");
    let (y2, y2_slot) = gc
        .alloc_flat_zeroed_rooted(32, crate::header::TYPE_ID_BYTE_ARRAY, 8, 0)
        .expect("y2");
    let y3 = Gc::new(&gc, 999u32).into_rooted();
    // SAFETY: `arena_flat_los` and `ext_flat_los` are rooted instances with a ref slot at `HEADER_SIZE`.
    unsafe {
        let s1 = arena_flat_los
            .cast::<u8>()
            .add(HEADER_SIZE)
            .cast::<AtomicPtr<ObjectHeader>>();
        (&*s1).store(y1, Ordering::Release);
        gc.write_barrier_ref(HeapRef(arena_flat_los), s1 as usize, HeapRef::NULL);

        let s2 = ext_flat_los
            .cast::<u8>()
            .add(HEADER_SIZE)
            .cast::<AtomicPtr<ObjectHeader>>();
        (&*s2).store(y2, Ordering::Release);
        gc.write_barrier_ref(HeapRef(ext_flat_los), s2 as usize, HeapRef::NULL);
    }
    *big_rust.child.write() = Some(y3.rooted_clone());
    // Unroot y1, y2, y3 so they survive strictly via the three OLD LOS card-scan paths!
    gc.unroot_flat_header(y1_slot, y1);
    gc.unroot_flat_header(y2_slot, y2);
    drop(y3);
    gc.collect_young();
    assert!(gc.arena().is_active_header(y1));
    assert!(gc.arena().is_active_header(y2));
    assert_eq!(big_rust.child.read().as_deref().copied(), Some(999));

    // Exercise `ChunkWork::Object` with a Rust GC object & `ChunkWork::Rust` fallback on a flat object.
    gc.request_collection(CollectionKind::Full);
    while !gc.satb_is_active() {
        if gc.step() {
            break;
        }
    }
    gc.work_pool
        .push_global_chunk(ChunkWork::Object(big_rust.header_ptr()));
    gc.work_pool
        .push_global_chunk(ChunkWork::rust_plain(arena_flat_los));
    gc.collect_full().expect("finish full");

    // Leave `ext_flat_los` live on a tiny collector drop to exercise `GarbageCollector::drop` external LOS cleanup.
    let drop_gc = GarbageCollector::with_config(Configuration::builder().threads(0).build());
    let ext_drop = drop_gc
        .arena
        .reserve_large_in_generation(big_inst_size, 64, big_inst_size, 0, 0, GEN_YOUNG)
        .expect("ext drop");
    let ext_drop_hdr = ext_drop.header;
    // SAFETY: freshly reserved external LOS header.
    unsafe {
        (*ext_drop_hdr).init(
            drop_gc.current_alloc_mark_word() | ext_drop.header_flags(),
            crate::header::TYPE_ID_BYTE_ARRAY,
            8,
        );
    }
    ext_drop.publish();
    drop(drop_gc);

    // Exercise `alloc_flat_zeroed_rooted_async` OOM recovery path (`allocation.rs` lines 84-87).
    let oom_gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .max_heap_bytes(256 * 1024)
            .build(),
    );
    let mut junk = Vec::new();
    for _ in 0..8 {
        if let Ok(pair) = oom_gc.alloc_flat_zeroed_rooted(
            32 * 1024,
            crate::header::TYPE_ID_BYTE_ARRAY,
            32 * 1000,
            0,
        ) {
            junk.push(pair);
        }
    }
    for (h, r) in junk {
        oom_gc.unroot_flat_header(r, h);
    }
    let mut fut = std::pin::pin!(oom_gc.alloc_flat_zeroed_rooted_async(
        32 * 1024,
        crate::header::TYPE_ID_BYTE_ARRAY,
        32 * 1000,
        0,
    ));
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let (h_async, r_async) = loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(res) => break res.expect("async flat alloc"),
            Poll::Pending => {
                let _ = oom_gc.step();
            }
        }
    };
    oom_gc.unroot_flat_header(r_async, h_async);

    gc.unroot_flat_header(ext_flat_slot, ext_flat_los);
    gc.unroot_flat_header(arena_flat_slot, arena_flat_los);
    drop(big_rust);
    let _ = gc.collect_full();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises allocation guards, flat cloning, unloadable mirrors, and multi-step Rust tracing"
)]
fn collector_flat_clone_guards_unloadable_mirrors_and_overflow_checks() {
    use crate::arena::MAX_IMMIX_OBJECT_SIZE;
    use crate::header::{
        BIAS_OWNER_SHIFT, HEADER_SIZE, INFLATED_LOCK_BIT, IS_REFERENCE_BIT, TYPE_ID_BYTE_ARRAY,
    };
    use crate::{FlatObjectKind, HeapRef, TraceProgress};
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    struct OverflowExternal(u8);
    // SAFETY: `OverflowExternal` contains no GC pointers.
    unsafe impl Trace for OverflowExternal {
        fn trace(&self, _collector: &GarbageCollector) {}
        fn external_size(&self) -> usize {
            usize::MAX - usize::from(self.0)
        }
    }

    struct MultiStepTrace {
        children: Vec<Gc<u32>>,
    }
    // SAFETY: `MultiStepTrace` visits all stored `Gc<u32>` handles in both `trace` and `trace_step`.
    unsafe impl Trace for MultiStepTrace {
        fn trace(&self, collector: &GarbageCollector) {
            for c in &self.children {
                c.trace(collector);
            }
        }
        fn trace_step(
            &self,
            collector: &GarbageCollector,
            offset: usize,
            budget: usize,
        ) -> TraceProgress {
            let end = (offset + budget.max(1)).min(self.children.len());
            if let Some(slice) = self.children.get(offset..end) {
                for child in slice {
                    child.trace(collector);
                }
            }
            if end < self.children.len() {
                TraceProgress::Continue(end)
            } else {
                TraceProgress::Complete
            }
        }
    }

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .incremental_step_size(1)
            .diagnostics(true)
            .build(),
    );
    gc.record_allocation(128);

    // try_alloc_flat_fast_unrooted rejects IS_REFERENCE_BIT and oversized requests.
    assert!(
        gc.try_alloc_flat_fast_unrooted(HEADER_SIZE, TYPE_ID_BYTE_ARRAY, 0, IS_REFERENCE_BIT)
            .is_none()
    );
    assert!(
        gc.try_alloc_flat_fast_unrooted(MAX_IMMIX_OBJECT_SIZE + 64, TYPE_ID_BYTE_ARRAY, 0, 0)
            .is_none()
    );

    // External memory byte overflow returns OutOfMemory cleanly.
    assert!(matches!(
        Gc::try_new(&gc, OverflowExternal(0)),
        Err(Error::OutOfMemory)
    ));

    // Zero-payload instance + ReferenceArray cloning (both normal and during active SATB).
    let empty_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(HEADER_SIZE).expect("header size"),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 1001,
        klass_owner: None,
    });
    let ref_arr_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::ReferenceArray,
        instance_size: 0,
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 1002,
        klass_owner: None,
    });
    let (empty_hdr, empty_slot) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE, empty_tid, 0, 0)
        .expect("empty inst");
    let (arr_hdr, arr_slot) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE + 16, ref_arr_tid, 2, 0)
        .expect("ref array");
    // Unregistered type_id fails in clone helpers.
    let (bad_hdr, bad_slot) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE, 999_998, 0, 0)
        .expect("unknown tid");

    let poll_clone = |hdr: *mut ObjectHeader| {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = std::pin::pin!(
            // SAFETY: `hdr` is a rooted flat header in `gc`.
            unsafe { gc.alloc_flat_clone_rooted_async(HeapRef(hdr)) }
        );
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(res) => return res,
                Poll::Pending => {
                    let _ = gc.step();
                }
            }
        }
    };

    // SAFETY: headers are rooted above.
    unsafe {
        let (c_empty, s_empty) = poll_clone(empty_hdr).expect("clone empty");
        gc.unroot_flat_header(s_empty, c_empty);

        assert!(gc.alloc_flat_clone_try_fast(HeapRef(bad_hdr)).is_err());
        assert!(poll_clone(bad_hdr).is_err());

        // revoke_biased_lock returns false when owner is set alongside INFLATED_LOCK_BIT.
        let owner_inflated = (7u64 << BIAS_OWNER_SHIFT) | INFLATED_LOCK_BIT;
        (*empty_hdr)
            .mark_word
            .fetch_or(owner_inflated, Ordering::AcqRel);
        assert!(!gc.revoke_biased_lock(empty_hdr));
        (*empty_hdr)
            .mark_word
            .fetch_and(!owner_inflated, Ordering::AcqRel);
    }

    // Unloadable type with distinct mirror_header & base_mirror_header shaded during SATB.
    let unload_tid = gc.types().register(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(HEADER_SIZE).expect("header size"),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 1003,
        klass_owner: None,
    });
    let (m1, s_m1) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE, empty_tid, 0, 0)
        .expect("m1");
    let (m2, s_m2) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE, empty_tid, 0, 0)
        .expect("m2");
    if let Some(entry) = gc.types().get_compiled(unload_tid) {
        entry.is_unloadable.store(true, Ordering::Release);
        entry.mirror_header.store(m1, Ordering::Release);
        entry.base_mirror_header.store(m2, Ordering::Release);
    }
    // Inactive SATB fast-return path.
    gc.shade_type_mirror_if_unloadable(unload_tid);

    // Multi-step Rust Trace object exercised through incremental steps + active SATB cloning.
    let children = vec![
        Gc::new(&gc, 1u32).into_rooted(),
        Gc::new(&gc, 2u32).into_rooted(),
        Gc::new(&gc, 3u32).into_rooted(),
    ];
    let multi = Gc::new(&gc, MultiStepTrace { children });
    gc.request_collection(CollectionKind::Full);
    // Advance into active marking so SATB is enabled.
    let _ = gc.step();
    gc.shade_type_mirror_if_unloadable(unload_tid);
    let (u_hdr, u_slot) = gc
        .alloc_flat_zeroed_rooted(HEADER_SIZE, unload_tid, 0, 0)
        .expect("unloadable alloc during satb");
    let (c_arr, s_arr) = poll_clone(arr_hdr).expect("clone ref array during satb");
    gc.unroot_flat_header(s_arr, c_arr);

    // Finish incremental cycle so MultiStepTrace::trace_step runs through Continue -> Complete.
    while !gc.step() {}

    // try_root_header_addr with 0 returns None.
    assert!(gc.try_root_header_addr(0, None, |_| true).is_none());

    gc.unroot_flat_header(u_slot, u_hdr);
    gc.unroot_flat_header(s_m1, m1);
    gc.unroot_flat_header(s_m2, m2);
    gc.unroot_flat_header(bad_slot, bad_hdr);
    gc.unroot_flat_header(arr_slot, arr_hdr);
    gc.unroot_flat_header(empty_slot, empty_hdr);
    drop(multi);
    let _ = gc.collect_full();

    // Max-memory exhaustion hits `try_reserve_managed_bytes_once` failure in fast unrooted path.
    let tiny = GarbageCollector::with_config(
        Configuration::builder()
            .threads(0)
            .max_heap_bytes(64)
            .build(),
    );
    assert!(
        tiny.try_alloc_flat_fast_unrooted(128, TYPE_ID_BYTE_ARRAY, 96, 0)
            .is_none()
    );
}
