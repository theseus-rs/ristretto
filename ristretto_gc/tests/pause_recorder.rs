//! Integration tests verifying that `PauseRecorder` captures real mutator stalls
//! across handshake self-scans, >90% occupancy allocation assists, and 100% occupancy
//! `make_room` recovery cycles.

#![cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration test assertions with fallible setup"
)]

use ristretto_gc::pause_recorder::{PauseRecorder, StallKind};
use ristretto_gc::{Configuration, FlatObjectKind, GarbageCollector, HEADER_SIZE, TypeDescriptor};
use std::sync::Arc;

fn register_byte_array_type(gc: &GarbageCollector) -> u32 {
    gc.register_type(TypeDescriptor {
        kind: FlatObjectKind::PrimitiveArray { element_size: 1 },
        instance_size: u32::try_from(HEADER_SIZE).unwrap_or(16),
        ref_offsets: Box::new([]),
        reference_kind: None,
        referent_offset: 0,
        klass_token: 0x2001,
        klass_owner: None,
    })
}

#[test]
fn records_handshake_self_scans_during_collection() -> Result<(), Box<dyn std::error::Error>> {
    let recorder = Arc::new(PauseRecorder::new(4096)?);
    let mut config = Configuration::builder()
        .max_heap_bytes(16 * 1024 * 1024)
        .allocation_threshold(usize::MAX)
        .build();
    config.pause_recorder = Some(recorder.clone());
    let gc = GarbageCollector::with_config(config);
    let byte_arr_ty = register_byte_array_type(&gc);
    let ctx = gc.register_context();

    let begin = recorder.begin_measurement();
    assert!(begin.is_some());

    ctx.with(|| -> ristretto_gc::Result<()> {
        for _ in 0..32 {
            let _ = gc.alloc_flat_zeroed(HEADER_SIZE + 256, byte_arr_ty, 256, 0)?;
        }
        ctx.flush();
        gc.collect_full()?;
        Ok(())
    })?;

    let end = recorder.end_measurement();
    assert!(end.is_some());

    drop(ctx);
    gc.stop()?;
    drop(gc);

    let recorder = Arc::try_unwrap(recorder)
        .map_err(|_| std::io::Error::other("recorder still referenced after GC teardown"))?;
    let snapshot = recorder.finish();

    let hs = snapshot.summary_for(StallKind::HandshakeSelfScan);
    assert!(
        hs.count >= 2,
        "expected RootScan + Remark handshake self-scans, got {hs:?}"
    );
    assert_eq!(hs.completed, hs.count);
    assert_eq!(hs.open, 0);
    assert!(hs.max_ns.is_some());
    assert!(hs.p99_ns.is_some());
    assert_eq!(snapshot.dropped_events, 0);
    assert_eq!(snapshot.open_events, 0);
    assert_eq!(snapshot.clock_errors, 0);
    assert_eq!(snapshot.measurement_state, "closed");

    let window = snapshot
        .measurement_by_kind()
        .ok_or("missing measurement window summary")?;
    assert!(
        window
            .get(StallKind::HandshakeSelfScan.index())
            .is_some_and(|summary| summary.count >= 2)
    );
    Ok(())
}

#[test]
fn records_allocation_assist_and_make_room_recovery_under_pressure()
-> Result<(), Box<dyn std::error::Error>> {
    let recorder = Arc::new(PauseRecorder::new(65_536)?);
    let mut config = Configuration::builder()
        .max_heap_bytes(2 * 1024 * 1024)
        .allocation_threshold(256 * 1024)
        .threads(0)
        .build();
    config.pause_recorder = Some(recorder.clone());
    let gc = GarbageCollector::with_config(config);
    let byte_arr_ty = register_byte_array_type(&gc);
    let ctx = gc.register_context();

    let begin = recorder.begin_measurement();
    assert!(begin.is_some());

    // Cooperative mode (0 background workers) on a tight 2 MiB heap guarantees:
    // 1. Small TLAB refills cross 90% occupancy (`AllocationAssist`) and self-scan
    //    attached mutator roots (`HandshakeSelfScan`).
    // 2. Large 512 KiB LOS allocations cross 100% occupancy (`MakeRoomRecovery`).
    ctx.with(|| -> ristretto_gc::Result<()> {
        for _ in 0..800 {
            let _ = gc.alloc_flat_zeroed(HEADER_SIZE + 8 * 1024, byte_arr_ty, 8 * 1024, 0)?;
        }
        for _ in 0..8 {
            let _ = gc.alloc_flat_zeroed(HEADER_SIZE + 512 * 1024, byte_arr_ty, 512 * 1024, 0)?;
        }
        Ok(())
    })?;

    let end = recorder.end_measurement();
    assert!(end.is_some());

    drop(ctx);
    gc.stop()?;
    drop(gc);

    let recorder = Arc::try_unwrap(recorder)
        .map_err(|_| std::io::Error::other("recorder still referenced after GC teardown"))?;
    let snapshot = recorder.finish();

    let hs = snapshot.summary_for(StallKind::HandshakeSelfScan);
    let assist = snapshot.summary_for(StallKind::AllocationAssist);
    let recovery = snapshot.summary_for(StallKind::MakeRoomRecovery);

    assert!(
        hs.count > 0,
        "expected non-zero HandshakeSelfScan stalls under pressure: {snapshot:?}"
    );
    assert!(
        assist.count > 0,
        "expected non-zero AllocationAssist stalls above 90% occupancy: {snapshot:?}"
    );
    assert!(
        recovery.count > 0,
        "expected non-zero MakeRoomRecovery stalls at 100% occupancy: {snapshot:?}"
    );
    assert_eq!(snapshot.dropped_events, 0);
    assert_eq!(snapshot.open_events, 0);
    assert_eq!(snapshot.clock_errors, 0);
    assert!(snapshot.max_stall_ns().is_some());
    for kind in StallKind::ALL {
        let summary = snapshot.summary_for(kind);
        assert!(summary.max_ns.is_some(), "missing max_ns for {kind:?}");
        assert!(summary.p99_ns.is_some(), "missing p99_ns for {kind:?}");
    }
    Ok(())
}
