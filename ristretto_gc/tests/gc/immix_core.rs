//! Milestone 1 core verification suite for the Generational Immix zero-STW collector:
//! - Flat 16-byte `ObjectHeader` + `TypeDescriptor` instances, primitive arrays, reference arrays
//! - 64 KiB block + 256-byte line-hole recycling with double-buffered line bitmaps
//! - Coalescing Arena LOS spans (32 KiB `Object[4097]`, 1 MiB `byte[]`) & dirty-card slice scanning
//! - Zero-STW asynchronous thread-local handshakes (detached/parked tasks never delay GC,
//!   attached mutators self-scan `ShadowFrame` + `HandleScope`)
//! - SATB pre-write barrier & generational old-to-young card marking
//! - Multi-threaded contention stress + TLAB bump-pointer throughput verification

#![expect(clippy::panic_in_result_fn, reason = "integration test assertions")]

use ristretto_gc::{
    Configuration, FlatObjectKind, GarbageCollector, HEADER_SIZE, HeapRef, ObjectHeader, Result,
    ShadowFrame, TypeDescriptor,
};
#[cfg(not(target_family = "wasm"))]
use ristretto_gc::{Gc, GcWeak, ReferenceKind, Trace};
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::atomic::{AtomicPtr, Ordering};

/// Flat 2-field Java-like Node:
/// - `[0..16]`  `ObjectHeader`
/// - `[16..24]` `next: AtomicPtr<ObjectHeader>` (reference field at offset 16)
/// - `[24..28]` `value: i32`
///
/// Total aligned size = 32 bytes.
const NODE_NEXT_OFFSET: usize = HEADER_SIZE;
const NODE_VALUE_OFFSET: usize = HEADER_SIZE + size_of::<HeapRef>();
const NODE_SIZE: usize = 32;

fn register_node_type(gc: &GarbageCollector) -> u32 {
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: u32::try_from(NODE_SIZE).unwrap_or(32),
        ref_offsets: vec![u32::try_from(NODE_NEXT_OFFSET).unwrap_or(16)].into_boxed_slice(),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 0x1001,
        klass_owner: None,
    })
}

fn register_byte_array_type(gc: &GarbageCollector) -> u32 {
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::PrimitiveArray { element_size: 1 },
        instance_size: u32::try_from(HEADER_SIZE).unwrap_or(16),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 0x1002,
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
        klass_token: 0x1003,
        klass_owner: None,
    })
}

#[expect(unsafe_code, reason = "direct flat object field access")]
unsafe fn node_set_value(node: HeapRef, value: i32) {
    // SAFETY: `NODE_VALUE_OFFSET` is aligned inside the 32-byte flat Node.
    #[expect(clippy::cast_ptr_alignment)]
    unsafe {
        node.0
            .cast::<u8>()
            .add(NODE_VALUE_OFFSET)
            .cast::<i32>()
            .write(value);
    }
}

#[expect(unsafe_code, reason = "direct flat object field access")]
unsafe fn node_get_value(node: HeapRef) -> i32 {
    // SAFETY: `NODE_VALUE_OFFSET` is aligned inside the 32-byte flat Node.
    #[expect(clippy::cast_ptr_alignment)]
    unsafe {
        node.0
            .cast::<u8>()
            .add(NODE_VALUE_OFFSET)
            .cast::<i32>()
            .read()
    }
}

#[expect(
    unsafe_code,
    reason = "direct flat object field access with write barrier"
)]
unsafe fn node_set_next(gc: &GarbageCollector, owner: HeapRef, next: HeapRef) {
    // SAFETY: `NODE_NEXT_OFFSET` is aligned inside the 32-byte flat Node.
    let slot = unsafe {
        &*owner
            .0
            .cast::<u8>()
            .add(NODE_NEXT_OFFSET)
            .cast::<AtomicPtr<ObjectHeader>>()
    };
    let old = HeapRef(slot.swap(next.0, Ordering::AcqRel));
    gc.write_barrier_ref(owner, std::ptr::from_ref(slot) as usize, old);
}

#[expect(unsafe_code, reason = "direct flat object field access")]
unsafe fn node_get_next(owner: HeapRef) -> HeapRef {
    // SAFETY: `NODE_NEXT_OFFSET` is aligned inside the 32-byte flat Node.
    let slot = unsafe {
        &*owner
            .0
            .cast::<u8>()
            .add(NODE_NEXT_OFFSET)
            .cast::<AtomicPtr<ObjectHeader>>()
    };
    HeapRef(slot.load(Ordering::Acquire))
}

#[test]
#[expect(unsafe_code, reason = "exercises flat Immix object layout and tracing")]
fn flat_instances_cycles_and_zero_drop_block_reclamation() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(16 * 1024 * 1024)
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let node_ty = register_node_type(&gc);
    let ctx = gc.register_context();

    // Build a 16-node cyclic chain rooted via HandleScope; verify survival across full GC.
    ctx.with_handle_scope(|scope| -> Result<()> {
        let head = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
        let rooted_head = scope.root(head);
        // SAFETY: freshly allocated 32-byte Node.
        unsafe {
            node_set_value(rooted_head.as_ref(), 0);
        }

        let mut prev = rooted_head.as_ref();
        for idx in 1..16i32 {
            let cur = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
            // SAFETY: freshly allocated 32-byte Node.
            unsafe {
                node_set_value(cur, idx);
                node_set_next(&gc, prev, cur);
            }
            prev = cur;
        }
        // Close cycle: tail -> head.
        // SAFETY: both nodes are live.
        unsafe {
            node_set_next(&gc, prev, rooted_head.as_ref());
        }

        // Retire active TLAB block so full GC sweeps it while cycle stays rooted via HandleScope!
        ctx.flush();
        gc.collect_full()?;

        // Walk all 16 nodes and verify exact sum = 0+1+...+15 = 120.
        let mut sum = 0i32;
        let mut cursor = rooted_head.as_ref();
        for _ in 0..16 {
            // SAFETY: cycle remained strongly rooted through `rooted_head`.
            unsafe {
                sum += node_get_value(cursor);
                cursor = node_get_next(cursor);
            }
        }
        assert_eq!(cursor, rooted_head.as_ref());
        assert_eq!(sum, 120);
        Ok(())
    })?;

    // HandleScope exited -> cycle is unreachable! Full GC reclaims entire block in O(1).
    ctx.flush();
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
#[expect(
    unsafe_code,
    reason = "exercises coalescing LOS ref-array dirty-card scanning"
)]
fn old_los_reference_array_keeps_young_node_alive_via_card_table() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(64 * 1024 * 1024)
            .promotion_age(1)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .build(),
    );
    let node_ty = register_node_type(&gc);
    let ref_arr_ty = register_ref_array_type(&gc);
    let byte_arr_ty = register_byte_array_type(&gc);
    let ctx = gc.register_context();

    // Allocate GcBench workload-4 shaped Object[4097] (~32.8 KiB LOS) + 1 MiB byte[].
    let arr_len: u32 = 4097;
    let arr_size = HEADER_SIZE + (arr_len as usize) * size_of::<HeapRef>();
    let big_bytes_len: u32 = 1024 * 1024;
    let big_bytes_size = HEADER_SIZE + (big_bytes_len as usize);

    ctx.with_handle_scope(|scope| -> Result<()> {
        let arr = gc.alloc_flat_zeroed(arr_size, ref_arr_ty, arr_len, 0)?;
        let rooted_arr = scope.root(arr);

        // Allocate a temporary 1 MiB byte[] that is NOT rooted and should be swept cleanly.
        let _dead_big = gc.alloc_flat_zeroed(big_bytes_size, byte_arr_ty, big_bytes_len, 0)?;

        // Young collection promotes `arr` to OLD (promotion_age = 1) and sweeps `_dead_big`.
        gc.collect_young();
        while !gc.step() {}
        // SAFETY: `rooted_arr` is live.
        assert!(unsafe { (&*rooted_arr.as_ref().0).is_old() });

        // Now allocate a YOUNG Node and store it ONLY at index 4096 of OLD `arr`!
        let young_node = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
        // SAFETY: `young_node` is freshly allocated; `arr` has 4097 slots.
        unsafe {
            node_set_value(young_node, 777);
            let elem_ptr = rooted_arr
                .as_ref()
                .payload_ptr()
                .cast::<AtomicPtr<ObjectHeader>>()
                .add(4096);
            let old = HeapRef((*elem_ptr).swap(young_node.0, Ordering::AcqRel));
            gc.write_barrier_ref(rooted_arr.as_ref(), elem_ptr as usize, old);
        }

        // Flush TLAB so young block is swept during Young GC; dirty card at index 4096 MUST retain `young_node`!
        ctx.flush();
        gc.collect_young();
        while !gc.step() {}

        // Verify `young_node` survived and retained exact value `777`!
        // SAFETY: `arr[4096]` survived via card-table barrier.
        unsafe {
            let elem_ptr = rooted_arr
                .as_ref()
                .payload_ptr()
                .cast::<AtomicPtr<ObjectHeader>>()
                .add(4096);
            let loaded = HeapRef((*elem_ptr).load(Ordering::Acquire));
            assert_eq!(loaded, young_node);
            assert_eq!(node_get_value(loaded), 777);
        }
        Ok(())
    })?;

    ctx.flush();
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
#[expect(unsafe_code, reason = "exercises JIT ShadowFrame chain root scanning")]
fn jit_shadow_frame_roots_and_detached_contexts_do_not_block_gc() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(16 * 1024 * 1024)
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let node_ty = register_node_type(&gc);

    // Context 1 stays permanently DETACHED (simulating a parked Tokio async task).
    let parked_ctx = gc.register_context();
    let parked_ref = parked_ctx.with_handle_scope(|scope| -> Result<HeapRef> {
        let n = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
        // SAFETY: freshly allocated Node.
        unsafe {
            node_set_value(n, 99);
        }
        let _ = scope.root(n);
        // Scope exits here, releasing `n`.
        Ok(n)
    })?;
    let _ = parked_ref;

    // Context 2 roots a flat Node ONLY inside a JIT linked ShadowFrame on the native stack.
    let active_ctx = gc.register_context();
    active_ctx.with(|| -> Result<()> {
        let live_node = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?;
        // SAFETY: freshly allocated Node.
        unsafe {
            node_set_value(live_node, 12345);
        }
        let mut slots = [live_node];
        let frame = ShadowFrame {
            prev: std::ptr::null(),
            count: 1,
            slots: slots.as_mut_ptr(),
        };
        active_ctx
            .slot()
            .shadow_frame_top
            .store(std::ptr::from_ref(&frame).cast_mut(), Ordering::Release);

        // Full GC runs to completion immediately with `parked_ctx` detached and scans `frame`!
        active_ctx.flush();
        gc.collect_full()?;

        // SAFETY: `live_node` was rooted in `ShadowFrame`.
        assert_eq!(unsafe { node_get_value(live_node) }, 12345);
        assert_eq!(gc.statistics()?.live_objects, 1);

        // Pop shadow frame -> next full GC reclaims `live_node`!
        active_ctx
            .slot()
            .shadow_frame_top
            .store(std::ptr::null_mut(), Ordering::Release);
        gc.collect_full()?;
        assert_eq!(gc.statistics()?.live_objects, 0);
        assert_eq!(gc.managed_bytes(), 0);
        Ok(())
    })?;
    drop(parked_ctx);
    drop(active_ctx);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn multithreaded_contention_with_background_workers_and_weak_refs() -> Result<()> {
    struct DropCounter(Arc<AtomicUsize>);
    // SAFETY: contains no managed GC references.
    #[expect(unsafe_code)]
    unsafe impl Trace for DropCounter {
        fn may_contain_gc_references() -> bool {
            false
        }
        fn trace(&self, _: &GarbageCollector) {}
    }
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .max_heap_bytes(32 * 1024 * 1024)
            .allocation_threshold(256 * 1024)
            .build(),
    );
    gc.start();

    let drops = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let node_ty = register_node_type(&gc);
    let per_thread = if cfg!(miri) { 20 } else { 500 };

    std::thread::scope(|scope| {
        for _ in 0..4 {
            let gc = gc.clone();
            let drops = drops.clone();
            let done = done.clone();
            scope.spawn(move || {
                let ctx = gc.register_context();
                ctx.with(|| {
                    let mut retained = Vec::new();
                    let mut weaks = Vec::new();
                    for idx in 0..per_thread {
                        let obj = Gc::new(&gc, DropCounter(drops.clone())).into_rooted();
                        if idx % 10 == 0 {
                            weaks.push(GcWeak::new(&obj, ReferenceKind::Weak, 0));
                            retained.push(obj);
                        }
                        if let Ok(_flat) = gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0) {
                            // Ephemeral flat object reclaimed by Immix sweep.
                        }
                    }
                    assert!(weaks.iter().all(|w| w.upgrade().is_some()));
                    drop(retained);
                });
                let _ = done.load(Ordering::Relaxed);
            });
        }
    });

    gc.stop()?;
    gc.collect_full()?;
    assert_eq!(drops.load(Ordering::Relaxed), 4 * per_thread);
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
fn tlab_bump_allocation_burst_and_reclamation() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(64 * 1024 * 1024)
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let node_ty = register_node_type(&gc);
    let ctx = gc.register_context();
    let count: usize = if cfg!(miri) { 256 } else { 200_000 };

    // Warm arena blocks first so we measure steady-state Immix TLAB bump speed (not cold OS page faults).
    ctx.with_tlab(|tlab, slot| -> Result<()> {
        for _ in 0..count {
            let r = tlab.alloc_flat_zeroed(&gc, slot, NODE_SIZE, node_ty, 0, 0)?;
            std::hint::black_box(r);
        }
        Ok(())
    })?;
    ctx.flush();
    gc.collect_full()?;

    let start = std::time::Instant::now();
    ctx.with_tlab(|tlab, slot| -> Result<()> {
        for _ in 0..count {
            let r = tlab.alloc_flat_zeroed(&gc, slot, NODE_SIZE, node_ty, 0, 0)?;
            std::hint::black_box(r);
        }
        Ok(())
    })?;
    let elapsed = start.elapsed();
    let ns_per_obj = elapsed.as_nanos() / (count as u128);
    eprintln!(
        "tlab_bump_allocation (warm): {count} x 32B zeroed flat objects in {elapsed:?} ({ns_per_obj} ns/obj)"
    );
    ctx.flush();
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
#[expect(
    unsafe_code,
    reason = "verifies card-tracked selective re-zeroing leaves every recycled LOS ref-array slot null"
)]
fn selective_los_reference_array_rezeroing_preserves_zero_invariant() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(16 * 1024 * 1024)
            .allocation_threshold(usize::MAX)
            .promotion_age(2)
            .full_collection_interval(usize::MAX)
            .build(),
    );
    let node_ty = register_node_type(&gc);
    let ref_arr_ty = register_ref_array_type(&gc);
    let byte_arr_ty = register_byte_array_type(&gc);
    let ctx = gc.register_context();

    let arr_len: u32 = 4097;
    let arr_size = HEADER_SIZE + (arr_len as usize) * size_of::<HeapRef>();
    let byte_len: u32 = 40_000;
    let byte_size = HEADER_SIZE + (byte_len as usize);

    // 1. Allocate & fill a 1-block primitive byte[] with non-zero bytes, then reclaim into `free_singles_zeroed`.
    ctx.with_handle_scope(|_scope| -> Result<()> {
        let bytes = gc.alloc_flat_zeroed(byte_size, byte_arr_ty, byte_len, 0)?;
        // SAFETY: `bytes` is a freshly allocated `byte_len`-byte primitive array.
        unsafe {
            std::ptr::write_bytes(bytes.payload_ptr(), 0xAA, byte_len as usize);
        }
        Ok(())
    })?;
    ctx.flush();
    gc.collect_young();
    while !gc.step() {}

    // 2. Repeatedly allocate 1-block ReferenceArrays from `free_singles_zeroed`, verify ALL 4097
    //    slots start null, then dirty sparse, boundary, and dense slots (with write barriers),
    //    reclaim via Young GC, and re-verify on the recycled block!
    for round in 0..4usize {
        ctx.with_handle_scope(|scope| -> Result<()> {
            let marker = scope.root(gc.alloc_flat_zeroed(NODE_SIZE, node_ty, 0, 0)?);
            let arr = scope.root(gc.alloc_flat_zeroed(arr_size, ref_arr_ty, arr_len, 0)?);
            let base = arr.as_ref().payload_ptr().cast::<AtomicPtr<ObjectHeader>>();
            for i in 0..(arr_len as usize) {
                // SAFETY: `i < arr_len`.
                let v = unsafe { (&*base.add(i)).load(Ordering::Acquire) };
                assert!(
                    v.is_null(),
                    "round {round}: recycled ReferenceArray slot {i} was non-null ({:#x})",
                    v.addr()
                );
            }
            let write_indices: Vec<usize> = match round {
                0 => vec![0, 63, 64, 2048, 4095, 4096],
                1 => (0..(arr_len as usize)).step_by(17).collect(),
                2 => (0..(arr_len as usize)).collect(),
                _ => vec![4096],
            };
            for idx in write_indices {
                // SAFETY: `idx < arr_len`, `marker` is rooted and live.
                unsafe {
                    let slot = base.add(idx);
                    let old = HeapRef((*slot).swap(marker.as_ref().0, Ordering::AcqRel));
                    gc.write_barrier_ref(arr.as_ref(), slot as usize, old);
                }
            }
            Ok(())
        })?;
        ctx.flush();
        gc.collect_young();
        while !gc.step() {}
    }

    // 3. Final recycled allocation must still observe 100% zeroed slots.
    ctx.with_handle_scope(|scope| -> Result<()> {
        let arr = scope.root(gc.alloc_flat_zeroed(arr_size, ref_arr_ty, arr_len, 0)?);
        let base = arr.as_ref().payload_ptr().cast::<AtomicPtr<ObjectHeader>>();
        for i in 0..(arr_len as usize) {
            // SAFETY: `i < arr_len`.
            let v = unsafe { (&*base.add(i)).load(Ordering::Acquire) };
            assert!(
                v.is_null(),
                "final check: slot {i} was non-null ({:#x})",
                v.addr()
            );
        }
        Ok(())
    })?;
    ctx.flush();
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}
