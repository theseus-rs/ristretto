//! Phase 1E integration tests for ZGC/Go adaptive GC pacing and .NET DATAS dynamic
//! heap-target, RSS trimming, and worker-count sizing.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert adaptive pacing behavior directly"
)]

use ristretto_gc::{
    Configuration, FlatObjectKind, GarbageCollector, Result, TYPE_ID_BYTE_ARRAY, TypeDescriptor,
};

fn register_node_type(gc: &GarbageCollector) -> u32 {
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::Instance,
        instance_size: 256,
        ref_offsets: Box::new([16]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 201,
        klass_owner: None,
    })
}

#[test]
fn unbounded_datas_scales_soft_target_and_debt_trigger_with_live_set() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .target_gc_cpu_percent(8)
            .diagnostics(true)
            .build(),
    );
    let initial_target = gc.soft_heap_target_bytes();

    // Build a ~20 MiB live working set (each 10 KiB byte array fits inside Immix blocks).
    let mut roots = Vec::with_capacity(2048);
    for _ in 0..2048 {
        roots.push(gc.alloc_flat_zeroed_rooted(10 * 1024, TYPE_ID_BYTE_ARRAY, 10_000, 0)?);
    }
    gc.collect_full()?;

    let grown_target = gc.soft_heap_target_bytes();
    let sched = gc.scheduling_statistics();
    assert!(sched.enabled);
    assert!(sched.samples >= 1);
    assert!(
        grown_target > initial_target && grown_target > 20 * 1024 * 1024,
        "DATAS soft target ({grown_target}) should grow above 20 MiB live set (initial={initial_target})"
    );
    assert!(
        sched.trigger_bytes > 8 * 1024 * 1024,
        "unbounded debt trigger ({}) should scale above legacy 8 MiB cliff",
        sched.trigger_bytes
    );
    assert!(
        sched.survival_ppm > 500_000,
        "expected high survival_ppm for rooted set, got {}",
        sched.survival_ppm
    );

    // Drop the entire 20 MiB working set and run Full GCs: soft target must decay cleanly.
    for (hdr, root) in roots {
        gc.unroot_flat_header(root, hdr);
    }
    for _ in 0..6 {
        gc.collect_full()?;
    }
    assert!(
        gc.soft_heap_target_bytes() < grown_target,
        "DATAS soft target ({}) should decay from peak ({grown_target}) after live set drops",
        gc.soft_heap_target_bytes()
    );
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn bounded_heap_adaptive_pacing_and_assist_prevent_oom_under_churn() -> Result<()> {
    let limit = 8 * 1024 * 1024;
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(1)
            .max_heap_bytes(limit)
            .diagnostics(true)
            .build(),
    );
    gc.start();
    let ctx = gc.register_context();
    let node_tid = register_node_type(&gc);

    // Churn 24 MiB (3x the 8 MiB hard heap cap!) via TLAB allocations.
    ctx.with(|| -> Result<()> {
        for _ in 0..(24 * 1024) {
            let (hdr, root) = gc.alloc_flat_zeroed_rooted(1024, node_tid, 0, 0)?;
            gc.unroot_flat_header(root, hdr);
        }
        Ok(())
    })?;

    let sched = gc.scheduling_statistics();
    assert!(sched.enabled);
    assert!(
        sched.requests > 0,
        "adaptive pacing should proactively request collections under bounded churn"
    );
    assert!(
        sched.samples > 0,
        "expected completed adaptive collection cycles"
    );
    assert!(
        sched.allocation_bytes_per_second.is_some(),
        "expected non-zero EWMA allocation_bytes_per_second on clocked host"
    );
    assert!(
        sched.reclamation_latency_ns.is_some(),
        "expected non-zero EWMA reclamation_latency_ns on clocked host"
    );

    gc.stop()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn soft_max_heap_steers_target_while_allowing_spikes_up_to_hard_limit() -> Result<()> {
    let soft_limit = 6 * 1024 * 1024;
    let hard_limit = 24 * 1024 * 1024;
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(hard_limit)
            .soft_max_heap_bytes(soft_limit)
            .target_gc_cpu_percent(10)
            .build(),
    );

    // Initially soft target must stay at or below `soft_max_heap_bytes`.
    assert!(
        gc.soft_heap_target_bytes() <= soft_limit,
        "initial soft target {} exceeded soft_max_heap_bytes {soft_limit}",
        gc.soft_heap_target_bytes()
    );

    // Temporarily spike live bytes to ~10 MiB (> soft_limit, < hard_limit): must NOT OOM!
    let mut spike = Vec::with_capacity(1024);
    for _ in 0..1024 {
        spike.push(gc.alloc_flat_zeroed_rooted(10 * 1024, TYPE_ID_BYTE_ARRAY, 10_000, 0)?);
    }
    gc.collect_full()?;
    assert!(gc.managed_bytes() > soft_limit && gc.managed_bytes() <= hard_limit);

    // Release spike and run Full GCs: soft target returns at or below `soft_limit`!
    for (hdr, root) in spike {
        gc.unroot_flat_header(root, hdr);
    }
    for _ in 0..8 {
        gc.collect_full()?;
    }
    assert!(
        gc.soft_heap_target_bytes() <= soft_limit,
        "soft target {} should return <= {soft_limit} once spike ends",
        gc.soft_heap_target_bytes()
    );
    Ok(())
}

#[test]
fn datas_auto_worker_target_scales_up_with_heap_and_back_down_when_idle() -> Result<()> {
    let gc = GarbageCollector::new();
    gc.start();
    // Starts single-worker on empty heap (zero wasted OS threads).
    assert_eq!(gc.registered_workers(), 1);
    assert_eq!(gc.active_worker_target(), 1);

    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let expected_cap = (cpus / 2).clamp(1, 8);

    // Allocate ~14 MiB of live objects so work exceeds multi-worker quantum (4 MiB/worker).
    let mut live = Vec::with_capacity(1400);
    for _ in 0..1400 {
        live.push(gc.alloc_flat_zeroed_rooted(10 * 1024, TYPE_ID_BYTE_ARRAY, 10_000, 0)?);
    }
    gc.collect_full()?;

    if expected_cap >= 2 {
        assert!(
            gc.active_worker_target() >= 2,
            "expected DATAS to scale active_worker_target >= 2 on {cpus}-core host, got {}",
            gc.active_worker_target()
        );
        assert!(
            gc.registered_workers() >= gc.active_worker_target(),
            "expected lazy worker pool ({}) to cover active_worker_target ({})",
            gc.registered_workers(),
            gc.active_worker_target()
        );
    }

    // Drop live heap and run several Full GCs: active_worker_target must step back down to 1!
    for (hdr, root) in live {
        gc.unroot_flat_header(root, hdr);
    }
    for _ in 0..8 {
        gc.collect_full()?;
    }
    assert_eq!(
        gc.active_worker_target(),
        1,
        "expected DATAS to scale active_worker_target back to 1 when heap is empty"
    );

    gc.stop()?;
    assert_eq!(gc.registered_workers(), 0);
    Ok(())
}
