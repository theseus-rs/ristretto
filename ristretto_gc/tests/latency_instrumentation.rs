//! End-to-end latency instrumentation tests (Phase 0B): verifies per-phase histograms,
//! handshake TTSP recording, TLAB refill/assist histograms, and cycle summary ring draining.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    clippy::unwrap_in_result,
    reason = "integration tests assert latency telemetry invariants directly"
)]

use ristretto_gc::{CollectionKind, Configuration, GarbageCollector, Gc, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

#[test]
fn end_to_end_latency_histograms_and_cycle_summaries_are_populated() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(16 * 1024 * 1024)
            .allocation_threshold(256 * 1024)
            .threads(2)
            .diagnostics(true)
            .build(),
    );
    gc.start();

    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let mutator_gc = gc.clone();
    let mutator_stop = stop.clone();
    let mutator_started = started.clone();
    let mutator = thread::spawn(move || {
        let ctx = mutator_gc.register_context();
        while !mutator_stop.load(Ordering::Relaxed) {
            ctx.with(|| {
                let mut batch = Vec::with_capacity(64);
                for i in 0..64u64 {
                    batch.push(Gc::with_collector(&mutator_gc, vec![i; 16]));
                }
                mutator_started.store(true, Ordering::Release);
                drop(batch);
            });
        }
    });

    // Wait until the mutator has performed at least one TLAB-backed batch allocation.
    while !started.load(Ordering::Acquire) {
        thread::yield_now();
    }

    // Run several explicit young + full collections to exercise every phase & handshake.
    for _ in 0..3 {
        gc.collect_young();
        while !gc.step() {}
    }
    gc.collect_full()?;

    stop.store(true, Ordering::Relaxed);
    mutator.join().unwrap();
    gc.stop()?;

    let diag = gc.diagnostics();
    assert!(diag.enabled);
    assert!(diag.clock_available);

    // Every GC phase histogram must have recorded completed cycles.
    assert!(diag.phase_begin_cycle.count >= 4);
    assert!(diag.phase_root_scan.count >= 4);
    assert!(diag.phase_marking.count >= 4);
    assert!(diag.phase_remark.count >= 4);
    assert!(diag.phase_ref_process.count >= 4);
    assert!(diag.phase_sweeping.count >= 4);
    assert!(diag.phase_finishing.count >= 4);

    // Both young and full totals + handshake round & TTSP + TLAB refills must be populated.
    assert!(diag.young_cycle_total.count >= 1);
    assert!(diag.full_cycle_total.count >= 1);
    assert!(diag.handshake_round.count >= 8);
    assert!(diag.handshake_ttsp.count >= 8);
    assert!(diag.tlab_refill.count >= 1);

    // Percentiles must be monotonic: min <= p50 <= p95 <= p99 <= p999 <= p9999 <= max.
    for snap in [
        diag.phase_root_scan,
        diag.phase_marking,
        diag.phase_sweeping,
        diag.handshake_round,
        diag.handshake_ttsp,
        diag.tlab_refill,
    ] {
        assert!(snap.min_ns <= snap.p50_ns);
        assert!(snap.p50_ns <= snap.p95_ns);
        assert!(snap.p95_ns <= snap.p99_ns);
        assert!(snap.p99_ns <= snap.p999_ns);
        assert!(snap.p999_ns <= snap.p9999_ns);
        assert!(snap.p9999_ns <= snap.max_ns);
    }

    // Ring buffer must contain structured summaries for both Young and Full cycles,
    // and draining must return each completed cycle exactly once.
    let recent = gc.recent_cycles();
    assert!(recent.len() >= 4);
    assert!(recent.iter().any(|c| c.kind == CollectionKind::Young));
    assert!(recent.iter().any(|c| c.kind == CollectionKind::Full));
    assert!(recent.iter().all(|c| c.handshake_count >= 2));

    let drained = gc.drain_completed_cycles();
    assert_eq!(drained.len(), recent.len());
    assert_eq!(gc.drain_completed_cycles().len(), 0);
    Ok(())
}

#[test]
fn diagnostics_disabled_leaves_histograms_empty() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(1)
            .diagnostics(false)
            .build(),
    );
    let _g = Gc::with_collector(&gc, 42u64);
    gc.collect_full()?;
    let diag = gc.diagnostics();
    assert!(!diag.enabled);
    assert_eq!(diag.phase_marking.count, 0);
    assert_eq!(diag.handshake_round.count, 0);
    assert_eq!(diag.handshake_ttsp.count, 0);
    assert_eq!(diag.tlab_refill.count, 0);
    // Cycle summary ring still records lightweight per-cycle metadata (JFR / JMX).
    assert_eq!(gc.recent_cycles().len(), 1);
    Ok(())
}
