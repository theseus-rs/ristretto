//! Layer 2 & Layer 3 concurrent correctness and heap-invariant verification stress tests.
//!
//! Exercises the opt-in runtime heap verifier (`ConfigurationBuilder::verify_heap(true)` and
//! `GarbageCollector::verify_heap()`) across multi-threaded flat JVM graphs, cross-generational
//! old->young mutations, rapid back-to-back handshakes, G1-TAMS newborn children, and LOS spans.
#![cfg(not(target_family = "wasm"))]
#![allow(unsafe_code)]
#![expect(
    clippy::panic_in_result_fn,
    clippy::unwrap_in_result,
    reason = "integration tests exercise raw flat JVM headers and assert GC invariants directly"
)]

use ristretto_gc::{
    Configuration, FlatObjectKind, GarbageCollector, Gc, HEADER_SIZE, HeapRef, ObjectHeader,
    Result, Trace, TypeDescriptor,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn register_node_type(gc: &GarbageCollector) -> u32 {
    // 16 B header + 8 B `next` ref + 8 B `payload` ref = 32 B instance.
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 32,
        ref_offsets: Box::new([16, 24]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 1,
        klass_owner: None,
    })
}

fn register_ref_array_type(gc: &GarbageCollector) -> u32 {
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::ReferenceArray,
        instance_size: u32::try_from(HEADER_SIZE).unwrap_or(16),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 2,
        klass_owner: None,
    })
}

unsafe fn write_flat_ref(
    gc: &GarbageCollector,
    owner: *mut ObjectHeader,
    byte_offset: usize,
    new_val: *mut ObjectHeader,
) {
    // SAFETY: caller guarantees `owner + byte_offset` is an aligned reference field/slot.
    let slot_ptr = unsafe { owner.cast::<u8>().add(byte_offset) };
    // SAFETY: valid atomic pointer slot inside live heap object.
    let slot = unsafe { &*slot_ptr.cast::<AtomicPtr<ObjectHeader>>() };
    let old_val = slot.load(Ordering::Acquire);
    gc.write_barrier_ref(HeapRef(owner), slot_ptr as usize, HeapRef(old_val));
    slot.store(new_val, Ordering::Release);
    // Mark card AFTER the store so concurrent scanners always see the new value once dirty.
    gc.write_barrier_ref(HeapRef(owner), slot_ptr as usize, HeapRef::NULL);
}

#[test]
fn concurrent_old_to_young_mutations_pass_heap_verifier() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(32 * 1024 * 1024)
            .allocation_threshold(512 * 1024)
            .threads(4)
            .promotion_age(1)
            .full_collection_interval(8)
            .verify_heap(true)
            .build(),
    );
    gc.start();

    let node_tid = register_node_type(&gc);
    let arr_tid = register_ref_array_type(&gc);

    // Allocate a long-lived old-generation spine array (64 slots) and promote it to GEN_OLD.
    let spine_len = 64u32;
    let spine_size = HEADER_SIZE + (spine_len as usize) * size_of::<HeapRef>();
    let (spine_hdr, spine_root) = gc.alloc_flat_zeroed_rooted(spine_size, arr_tid, spine_len, 0)?;

    // Promote spine into GEN_OLD via repeated young GCs.
    for _ in 0..3 {
        gc.collect_young();
        while !gc.step() {}
    }

    let stop = Arc::new(AtomicBool::new(false));
    let ops = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();

    for tid in 0..4usize {
        let gc = gc.clone();
        let stop = stop.clone();
        let ops = ops.clone();
        let spine_addr = spine_hdr as usize;
        handles.push(thread::spawn(move || {
            let ctx = gc.register_context();
            let spine = std::ptr::with_exposed_provenance_mut::<ObjectHeader>(spine_addr);
            let mut iter = 0usize;
            while !stop.load(Ordering::Relaxed) {
                ctx.with(|| {
                    // Allocate a small young chain (node -> child) and install into old spine.
                    let Ok((child, child_root)) = gc.alloc_flat_zeroed_rooted(32, node_tid, 0, 0)
                    else {
                        return;
                    };
                    let Ok((parent, parent_root)) = gc.alloc_flat_zeroed_rooted(32, node_tid, 0, 0)
                    else {
                        gc.unroot_flat_header(child_root, child);
                        return;
                    };
                    // SAFETY: `parent` and `spine` are live rooted flat objects.
                    unsafe {
                        write_flat_ref(&gc, parent, 16, child);
                        let slot_idx = (tid * 16) + (iter % 16);
                        write_flat_ref(
                            &gc,
                            spine,
                            HEADER_SIZE + slot_idx * size_of::<HeapRef>(),
                            parent,
                        );
                    }
                    // Unroot local handles: `parent` and `child` are now reachable ONLY through OLD `spine`!
                    gc.unroot_flat_header(parent_root, parent);
                    gc.unroot_flat_header(child_root, child);
                    ops.fetch_add(1, Ordering::Relaxed);
                });
                iter += 1;
            }
        }));
    }

    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(250) {
        gc.collect_young();
        thread::sleep(Duration::from_millis(2));
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().unwrap();
    }

    // Quiescent full verification: all old->young cards, bitmaps, and exact accounting must hold!
    gc.stop()?;
    let report = gc.verify_heap()?;
    assert!(ops.load(Ordering::Relaxed) > 0);
    assert!(report.blocks_checked > 0);
    assert!(report.objects_checked >= 1);

    gc.unroot_flat_header(spine_root, spine_hdr);
    gc.collect_full()?;
    let final_report = gc.verify_heap()?;
    assert_eq!(final_report.objects_checked, 0);
    Ok(())
}

#[test]
fn rapid_back_to_back_handshakes_never_stall_tight_mutator_loops() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .verify_heap(true)
            .build(),
    );
    gc.start();

    let stop = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicUsize::new(0));
    let polls = Arc::new(AtomicUsize::new(0));
    let mut mutators = Vec::new();

    for _ in 0..4 {
        let gc = gc.clone();
        let stop = stop.clone();
        let ready = ready.clone();
        let polls = polls.clone();
        mutators.push(thread::spawn(move || {
            let ctx = gc.register_context();
            ctx.with(|| {
                let slot = ctx.slot();
                ready.fetch_add(1, Ordering::Release);
                while !stop.load(Ordering::Relaxed) {
                    if slot.safepoint_flag.load(Ordering::Acquire) != 0 {
                        slot.acknowledge_self_with_epoch(gc.handshake().epoch_atomic(), |hdr| {
                            let _ = hdr;
                        });
                        polls.fetch_add(1, Ordering::Relaxed);
                    }
                    std::hint::spin_loop();
                }
            });
        }));
    }

    // Wait until all mutators are registered, attached, and polling so every handshake round
    // exercises live attached-mutator safepoint acknowledgment.
    while ready.load(Ordering::Acquire) < 4 {
        thread::yield_now();
    }

    // Fire 100 rapid back-to-back handshakes; any safepoint-flag clobber would deadlock here!
    for _ in 0..100 {
        gc.handshake().execute_handshake(None, 0, false, |_| {});
    }

    stop.store(true, Ordering::Release);
    for m in mutators {
        m.join().unwrap();
    }
    assert!(polls.load(Ordering::Relaxed) > 0);
    gc.stop()?;
    Ok(())
}

#[test]
fn tams_newborn_rust_object_retains_sweepable_children_during_marking() -> Result<()> {
    #[derive(Debug)]
    struct Holder {
        child: Gc<u64>,
    }

    // SAFETY: visits the sole managed edge `child`.
    unsafe impl Trace for Holder {
        fn trace(&self, collector: &GarbageCollector) {
            self.child.trace(collector);
        }

        unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
            // SAFETY: forwarded to `Trace::unroot` on `Gc<u64>`.
            unsafe {
                <Gc<u64> as Trace>::unroot(&mut self.child, owner);
            }
        }
    }

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .verify_heap(true)
            .build(),
    );

    // Allocate sweepable young children BEFORE marking starts so they sit in sweepable blocks.
    #[expect(
        clippy::needless_collect,
        reason = "children must be allocated before gc.collect() starts the mark cycle"
    )]
    let children: Vec<Gc<u64>> = (0..64u64)
        .map(|v| Gc::with_collector(&gc, v).clone_gc())
        .collect();

    // Start a full collection and step through RootScan so `tams_cycle_id` is published!
    gc.collect();
    // Step once to move Idle -> RootScan -> Marking (tams_cycle_id now active!).
    let _ = gc.step();
    assert!(gc.current_tams_cycle_id() > 0);

    // Allocate Holders in fresh G1-TAMS-protected blocks during Marking, transferring children.
    let holders: Vec<ristretto_gc::GcRootGuard<Holder>> = children
        .into_iter()
        .map(|child| Gc::with_collector(&gc, Holder { child }))
        .collect();

    // Finish the cycle completely and verify every child survived with intact payload!
    while !gc.step() {}
    for (idx, h) in holders.iter().enumerate() {
        assert_eq!(*h.child, idx as u64);
    }
    let report = gc.verify_heap()?;
    assert!(report.objects_checked >= 128);
    Ok(())
}

#[test]
fn heap_verifier_detects_clean_card_on_old_to_young_reference() -> Result<()> {
    let gc = GarbageCollector::with_config(Configuration::builder().promotion_age(1).build());
    let node_tid = register_node_type(&gc);

    // Create parent and promote it into GEN_OLD.
    let (old_parent, old_root) = gc.alloc_flat_zeroed_rooted(32, node_tid, 0, 0)?;
    for _ in 0..3 {
        gc.collect_young();
        while !gc.step() {}
    }
    // SAFETY: `old_parent` is rooted.
    assert!(unsafe { (&*old_parent).is_old() });

    // Clear old_parent's card to clean via a young GC BEFORE allocating `young_child`.
    gc.collect_young();
    while !gc.step() {}

    // Create a fresh young child (still GEN_YOUNG).
    let (young_child, young_root) = gc.alloc_flat_zeroed_rooted(32, node_tid, 0, 0)?;
    // SAFETY: `young_child` is rooted.
    assert!(unsafe { !(&*young_child).is_old() });

    // Deliberately write `old_parent.next = young_child` WITHOUT calling the write barrier.
    // SAFETY: `old_parent + 16` is a valid aligned reference field.
    unsafe {
        let slot = &*old_parent
            .cast::<u8>()
            .add(16)
            .cast::<AtomicPtr<ObjectHeader>>();
        slot.store(young_child, Ordering::Release);
    }

    // Verifier MUST catch the missing card mark!
    let err = gc
        .verify_heap()
        .expect_err("heap verifier must flag OLD->YOUNG reference on a clean card");
    assert!(
        err.to_string().contains("GENERATIONAL CARD VIOLATION"),
        "unexpected error: {err}"
    );

    // Now invoke the write barrier properly; verifier MUST succeed!
    gc.write_barrier_ref(
        HeapRef(old_parent),
        (old_parent as usize) + 16,
        HeapRef::NULL,
    );
    let report = gc.verify_heap()?;
    assert_eq!(report.old_to_young_edges_checked, 1);

    gc.unroot_flat_header(young_root, young_child);
    gc.unroot_flat_header(old_root, old_parent);
    Ok(())
}

#[test]
fn green_tea_coalesces_pages_skips_leaf_arrays_and_chunks_large_ref_arrays() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(64 * 1024 * 1024)
            .threads(4)
            .diagnostics(true)
            .verify_heap(true)
            .build(),
    );
    gc.start();

    let node_tid = register_node_type(&gc);
    let arr_tid = register_ref_array_type(&gc);

    // 1. Allocate a 1,600-element flat ReferenceArray (> REF_ARRAY_CHUNK_THRESHOLD = 512)
    //    referencing a multi-block graph of 4,800 flat JVM nodes (32 B each) + leaf byte arrays.
    let arr_len = 1_600u32;
    let arr_size = HEADER_SIZE + (arr_len as usize) * size_of::<HeapRef>();
    let (arr_hdr, arr_root) = gc.alloc_flat_zeroed_rooted(arr_size, arr_tid, arr_len, 0)?;

    for i in 0..(arr_len as usize) {
        let (n1, r1) = gc.alloc_flat_zeroed_rooted(32, node_tid, 0, 0)?;
        let (n2, r2) = gc.alloc_flat_zeroed_rooted(32, node_tid, 0, 0)?;
        let (leaf, r_leaf) =
            gc.alloc_flat_zeroed_rooted(HEADER_SIZE + 64, ristretto_gc::TYPE_ID_BYTE_ARRAY, 64, 0)?;
        // SAFETY: `n1`, `n2`, `arr_hdr` are live rooted objects.
        unsafe {
            write_flat_ref(&gc, n2, 16, leaf);
            write_flat_ref(&gc, n1, 16, n2);
            write_flat_ref(&gc, arr_hdr, HEADER_SIZE + i * size_of::<HeapRef>(), n1);
        }
        gc.unroot_flat_header(r_leaf, leaf);
        gc.unroot_flat_header(r2, n2);
        gc.unroot_flat_header(r1, n1);
    }

    // Run a Full GC with 4 parallel Green Tea workers & heap verifier (`mark_bitmap == scanned_bitmap`).
    gc.collect_full()?;
    let cycles = gc.recent_cycles();
    let last = cycles.last().expect("at least one completed cycle");
    // 1 + 1600*3 = 4,801 live objects must survive and coalesce into far fewer 8 KiB pages!
    assert!(last.pages_scanned > 0);
    assert!(
        last.pages_scanned < 500,
        "expected Green Tea page coalescing, got {} pages scanned",
        last.pages_scanned
    );

    let report = gc.verify_heap()?;
    assert_eq!(report.objects_checked, 1 + (arr_len as usize) * 3);

    // 2. Pure leaf heap test: after unrooting graph and keeping only byte[] leaves, zero pages need scanning.
    gc.unroot_flat_header(arr_root, arr_hdr);
    gc.collect_full()?;
    let mut leaves = Vec::new();
    for _ in 0..128 {
        leaves.push(gc.alloc_flat_zeroed_rooted(
            HEADER_SIZE + 128,
            ristretto_gc::TYPE_ID_BYTE_ARRAY,
            128,
            0,
        )?);
    }
    gc.collect_full()?;
    let leaf_cycle = gc.recent_cycles().pop().expect("leaf cycle summary");
    assert_eq!(
        leaf_cycle.pages_scanned, 0,
        "pure leaf byte[] heap must skip Green Tea page queueing completely"
    );
    for (hdr, root) in leaves {
        gc.unroot_flat_header(root, hdr);
    }
    gc.stop()?;
    Ok(())
}
