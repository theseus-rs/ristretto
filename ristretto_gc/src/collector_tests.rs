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
            gc.begin_cycle_locked(&mut cycle, kind);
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
        gc.begin_cycle_locked(&mut cycle, CollectionKind::Full);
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
        gc.begin_cycle_locked(&mut cycle, CollectionKind::Full);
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
