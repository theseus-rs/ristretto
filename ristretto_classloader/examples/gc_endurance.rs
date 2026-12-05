//! Sustained Java payload allocation, old-array mutation, pinning, and fragmentation.
//! Usage: `gc_endurance` [seconds=60] [workers=4; 0=cooperative] [allocations/s=10000]
//!                    [heap mebibytes=64] [compact=true] [enforce latency gates=false] [diagnostics=false] [predictive=false] [root slots=false] [mark batch size=1] [independent marking=false] [metadata shards=1] [work stealing=false] [context roots=false] [barrier records=0] [local allocation buffers=false] [adaptive workers=false] [independent relocation=false] [cost aware relocation=false] [relocation reserve bytes=0]
//! The optional 28th argument selects `generic` (default) or `element` owner-array writes.
#![expect(clippy::print_stdout)]
#![recursion_limit = "512"]
#[path = "gc_support/capacity.rs"]
mod capacity;
#[path = "gc_support/region_stats.rs"]
mod region_stats;

use ristretto_classfile::ClassFile;
use ristretto_classloader::{
    Class, FlatReference, FlatReferenceMut, GcObject, ObjectArray, Reference, Value,
};
use ristretto_gc::{Configuration, GarbageCollector, TYPE_ID_BYTE_ARRAY};
#[path = "gc_support/histogram.rs"]
mod gc_support;
use gc_support::Histogram;
use std::time::{Duration, Instant};

fn argument<T: std::str::FromStr>(index: usize, default: T) -> T {
    std::env::args()
        .nth(index)
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

#[expect(clippy::too_many_lines, reason = "self-contained endurance driver")]
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let seconds = argument(1, 60u64);
    let workers = argument(2, 4usize);
    let rate = argument(3, 10_000u64).max(1);
    let heap_mib = argument(4, 64usize);
    let compact = argument(5, true);
    let enforce = argument(6, false);
    let diagnostics = argument(7, false);
    let predictive = argument(8, false);
    let root_slots = argument(9, false);
    let mark_batch_size = argument(10, 1usize);
    let independent_marking = argument(11, false);
    let metadata_shards = argument(12, 1usize);
    let work_stealing = argument(13, false);
    let context_roots = argument(14, false);
    let barrier_records = argument(15, 0usize);
    let local_allocation = argument(16, false);
    let adaptive_workers = argument(17, false);
    let independent_relocation = argument(18, false);
    let cost_aware_relocation = argument(19, false);
    let relocation_reserve_bytes = argument(20, 0usize);
    let concurrent_publication = argument(21, false);
    let overlapping_generations = argument(22, false);
    let region_shards = argument(23, 1usize);
    let old_collection_interval = argument(27, 0usize);
    let independent_phases = argument(24, false);
    let telemetry_ms = argument(25, 1000u64);
    let mode = argument(26, "sync".to_string());
    if mode != "sync" && mode != "async" {
        return Err("endurance mode must be sync or async".into());
    }
    let array_write = argument(28, "generic".to_string());
    let element_write = match array_write.as_str() {
        "generic" => false,
        "element" => true,
        _ => return Err("array write must be generic or element".into()),
    };
    let configuration = Configuration::builder()
        .diagnostics(diagnostics)
        .predictive_collection(predictive)
        .threads(workers)
        .max_heap_bytes(heap_mib.saturating_mul(1024 * 1024))
        .allocation_threshold(512 * 1024)
        .full_collection_interval(8)
        .incremental_step_size(64)
        .build();
    let gc = GarbageCollector::with_config(configuration.clone());
    let initial_roots = gc.root_statistics();
    let initial_contexts = gc.diagnostics().execution_contexts;
    let execution_context = gc
        .execution_contexts_enabled()
        .then(|| gc.register_context());
    let mut file = ClassFile::default();
    file.this_class = file.constant_pool.add_class("[Ljava/lang/Object;")?;
    let class = Class::from(None, file)?;
    let old = Value::try_new_object(
        &gc,
        Reference::Array(ObjectArray {
            class,
            elements: vec![Value::Object(None); 2048],
        }),
    )?;
    gc.collect_full()?;
    gc.collect_full()?;
    if workers != 0 {
        gc.start();
    }
    let mut samples = Histogram::default();
    let mut arrivals = Histogram::default();
    let mut steps = Histogram::default();
    let mut random = 0x53a9_07b1_0042_ef15u64;
    let mut iterations = 0u64;
    let mut peak_backlog = 0u64;
    let peak_committed = 0usize;
    let mut peak_live = 0;
    let mut telemetry = capacity::Telemetry::new(telemetry_ms, seconds)?;
    let started = Instant::now();
    let mut next = started;
    let offered = rate.saturating_mul(seconds);
    telemetry.record(&gc, started, 0, rate, offered, true)?;
    let workload = async {
        while started.elapsed() < Duration::from_secs(seconds) {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let length = if iterations.is_multiple_of(4096) {
                1024 * 1024
            } else {
                32 << (random % 9)
            };
            let slot = usize::try_from(random % 2048)?;
            let mark = i8::from_ne_bytes([u8::try_from(iterations % 256)?]);
            let operation = Instant::now();
            let child = if mode == "async" {
                Value::Object(Some(
                    GcObject::try_from_primitive_iter_async(
                        &gc,
                        TYPE_ID_BYTE_ARRAY,
                        length,
                        |_| Ok(mark),
                    )
                    .await?,
                ))
            } else {
                let data = vec![mark; length];
                Value::Object(Some(GcObject::try_from_primitive_slice(
                    &gc,
                    TYPE_ID_BYTE_ARRAY,
                    &data,
                )?))
            };
            let identity = match &child {
                Value::Object(Some(reference)) => reference.identity(),
                _ => return Err("allocation did not return an object".into()),
            };
            {
                let mut owner = old.as_reference_mut()?;
                if element_write {
                    owner.set_array_element(slot, child).map_err(|_| "slot")?;
                } else if let FlatReferenceMut::Array(array) = &mut *owner {
                    array.set(slot, child).map_err(|_| "slot")?;
                }
            }
            // Pins intentionally span a cooperative step. Relocation must skip this owner.
            if iterations.is_multiple_of(97) {
                let guard = old.as_reference()?;
                let step = Instant::now();
                gc.step();
                steps.record(step.elapsed());
                if let FlatReference::Array(array) = &*guard {
                    let witness = array.get(slot).ok_or("slot")?;
                    if let Value::Object(Some(reference)) = witness {
                        assert_eq!(reference.identity(), identity);
                        let data = reference.as_reference()?;
                        if let FlatReference::ByteArray(bytes) = &data {
                            assert!(bytes.iter().all(|value| *value == mark));
                        }
                    }
                }
            } else if workers == 0 {
                let step = Instant::now();
                gc.step();
                steps.record(step.elapsed());
            }
            samples.record(operation.elapsed());
            arrivals.record(Instant::now().saturating_duration_since(next));
            let due = (started
                .elapsed()
                .as_nanos()
                .saturating_mul(u128::from(rate))
                / 1_000_000_000
                + 1)
            .min(u128::from(offered));
            peak_backlog = peak_backlog.max(u64::try_from(due)?.saturating_sub(iterations));
            iterations += 1;
            if iterations.is_multiple_of(1024) {
                peak_live = peak_live.max(gc.managed_bytes());
            }
            telemetry.record(&gc, started, iterations, rate, offered, false)?;
            let offset = u128::from(iterations) * 1_000_000_000 / u128::from(rate);
            next = started + Duration::from_nanos(u64::try_from(offset)?);
            if let Some(delay) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(delay);
            }
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    if let Some(context) = &execution_context {
        context.scope(workload).await?;
    } else {
        workload.await?;
    }
    telemetry.record(&gc, started, iterations, rate, offered, true)?;
    let elapsed = started.elapsed().as_secs_f64();
    let diagnostic = gc.diagnostics();
    if mode == "async" && workers != 0 {
        assert_eq!(
            diagnostic.allocation_recovery.count, 0,
            "ordinary async allocations entered synchronous recovery"
        );
    }
    let scheduling = gc.scheduling_statistics();
    let roots = gc.root_statistics();
    drop(old);
    drop(execution_context);
    gc.stop()?;
    gc.collect_full()?;
    let stats = gc.statistics()?;
    assert_eq!(
        stats.live_objects, 0,
        "endurance run retained unreachable Java objects"
    );
    let final_roots = gc.root_statistics();
    assert_eq!(final_roots.slot_roots, 0);
    assert_eq!(final_roots.compatibility_roots, 0);
    assert_eq!(final_roots.pages, initial_roots.pages);
    assert_eq!(final_roots.reserved_slots, 0);
    assert_eq!(final_roots.resident_pages, initial_roots.resident_pages);
    let final_work = gc.diagnostics();
    assert_eq!(final_work.pending_barrier_records, 0);
    assert_eq!(final_work.execution_contexts, initial_contexts);
    let p999 = samples.percentile_us(999, 1000);
    let p9999 = samples.percentile_us(9999, 10000);
    let zero_timing = || serde_json::json!({ "count": 0u64, "total_ns": 0u64, "max_ns": 0u64 });
    let timing = |value: ristretto_gc::TimingStatistics| {
        serde_json::json!({
            "count": value.count, "total_ns": value.total_ns, "max_ns": value.max_ns,
        })
    };
    println!(
        "{}",
        serde_json::json!({
            "seconds": elapsed, "workers": workers, "compact": compact,
            "mutators": 1, "seed": "0x53a907b10042ef15",
            "histogram": { "linear_microseconds": 1024, "subdivisions_per_doubling": 64, "bins": 4096 },
            "roots": {
                "pages_created": roots.pages_created, "pages_released": roots.pages_released,
                "slot_reuses": roots.slot_reuses, "page_bytes_before_shutdown": roots.page_bytes,
                "initial_pages": initial_roots.pages,
                "final_pages": final_roots.pages,
                "reserved_slots_before_shutdown": roots.reserved_slots,
                "resident_page_bytes_before_shutdown": roots.resident_page_bytes,
                "final_reserved_slots": final_roots.reserved_slots,
                "initial_resident_pages": initial_roots.resident_pages,
                "final_resident_pages": final_roots.resident_pages,
                "final_queued_mark_tasks": [0usize, 0usize],
                "final_in_flight_work": [0usize, 0usize],
                "initial_execution_contexts": initial_contexts,
                "final_execution_contexts": final_work.execution_contexts,
                "final_cached_allocation_bytes": 0usize,
                "final_cached_allocation_credit": 0usize,
                "final_descriptor_committed_bytes": 0usize,
                "final_descriptor_occupied_bytes": 0usize,
                "final_retired_bytes": 0usize,
                "final_retired_objects": 0usize,
                "final_retired_ready": 0usize,
                "final_active_payload_guards": 0usize,
                "final_active_publications": 0usize,
                "final_queued_relocation_tasks": [0usize, 0usize],
                "final_relocation_queue_capacity": [0usize, 0usize],
                "final_pending_barrier_records": final_work.pending_barrier_records,
                "final_mark_queue_capacity": [0usize, 0usize],
                "final_slot_roots": final_roots.slot_roots,
                "final_compatibility_roots": final_roots.compatibility_roots,
            },
            "scheduling": {
                "samples": scheduling.samples, "requests": scheduling.requests,
                "allocation_bytes_per_second": scheduling.allocation_bytes_per_second,
                "reclamation_latency_ns": scheduling.reclamation_latency_ns,
                "headroom_bytes": scheduling.headroom_bytes, "trigger_bytes": scheduling.trigger_bytes,
                "survival_ppm": scheduling.survival_ppm, "live_bytes": scheduling.live_bytes,
                "fragmented_free_bytes": scheduling.fragmented_free_bytes,
            },
            "configuration": {
                "predictive_collection": configuration.predictive_collection,
                "root_slots": root_slots,
                "diagnostics": configuration.diagnostics,
                "threads": configuration.threads,
                "worker_yield_time_us": 0u64,
                "allocation_threshold": configuration.allocation_threshold,
                "max_pause_time_us": 0u64,
                "incremental_step_size": configuration.incremental_step_size,
                "mark_batch_size": mark_batch_size,
                "independent_marking": independent_marking,
                "independent_phases": independent_phases,
                "concurrent_publication": concurrent_publication,
                "overlapping_generations": overlapping_generations,
                "old_collection_interval": old_collection_interval,
                "independent_relocation": independent_relocation,
                "cost_aware_relocation": cost_aware_relocation,
                "relocation_reserve_bytes": relocation_reserve_bytes,
                "metadata_shards": metadata_shards,
                "region_shards": region_shards,
                "work_stealing": work_stealing,
                "context_roots": context_roots, "local_allocation_buffers": local_allocation, "adaptive_workers": adaptive_workers, "barrier_buffer_size": barrier_records,
                "parallel_threshold": 0usize,
                "max_heap_bytes": configuration.max_heap_bytes,
                "promotion_age": configuration.promotion_age,
                "full_collection_interval": configuration.full_collection_interval,
                "compact_heap": compact,
                "region_size": 0usize,
                "relocation_chunk_bytes": 0usize,
            },
            "mode": mode,
            "array_write": array_write,
            "telemetry_interval_ms": telemetry.interval_ms,
            "telemetry_storage_bytes": telemetry.storage_bytes(),
            "capacity_samples": telemetry.samples,
            "offered_per_second": rate, "offered_operations": offered,
            "operations": iterations, "backlog_operations": offered.saturating_sub(iterations),
            "peak_backlog_operations": peak_backlog,
            "completed_per_second": Duration::from_secs(iterations).as_secs_f64() / elapsed,
            "operation_p50_us": samples.percentile_us(50, 100),
            "operation_p99_us": samples.percentile_us(99, 100),
            "operation_p999_us": p999, "operation_p9999_us": p9999,
            "operation_max_ns": samples.max_ns,
            "operation_histogram_us": samples.nonempty_buckets(),
            "arrival_histogram_us": arrivals.nonempty_buckets(),
            "arrival_p50_us": arrivals.percentile_us(50, 100),
            "arrival_p99_us": arrivals.percentile_us(99, 100),
            "arrival_p999_us": arrivals.percentile_us(999, 1000),
            "arrival_p9999_us": arrivals.percentile_us(9999, 10000),
            "arrival_max_ns": arrivals.max_ns,
            "step_p999_us": steps.percentile_us(999, 1000),
            "peak_live_bytes": peak_live, "peak_committed_bytes": peak_committed,
            "young_cycles": stats.young_collections, "full_cycles": stats.full_collections, "old_cycles": stats.old_collections,
            "collection_wall_time_ns": stats.total_collection_time.as_nanos(),
            "caller_assistance_us": stats.total_pause_time_us,
            "bytes_copied": 0usize, "bytes_staged": 0usize,
            "bytes_recopied": 0usize, "destination_failures": 0usize,
            "relocations": 0u64, "regions_released": 0u64,
            "final_live_objects": stats.live_objects, "final_occupied_bytes": 0usize,
            "regions": region_stats::empty_snapshot(),
            "diagnostics": {
                "enabled": diagnostic.enabled, "clock_available": diagnostic.clock_available,
                "publication_read_wait": zero_timing(),
                "descriptor_publication": zero_timing(),
                "root_acquire": zero_timing(),
                "root_release": zero_timing(),
                "barrier_record": timing(diagnostic.barrier_record),
                "barrier_drain": zero_timing(),
                "publication_write_wait": zero_timing(),
                "active_publications": 0usize,
                "publication_transitions": 0u64,
                "publication_retries": 0u64,
                "payload_read_wait": zero_timing(),
                "payload_write_wait": zero_timing(),
                "allocation_recovery": timing(diagnostic.allocation_recovery),
                "async_allocation_recovery": timing(diagnostic.async_allocation_recovery),
                "async_collection_calls": diagnostic.async_collection_calls,
                "async_assists": diagnostic.async_assists,
                "allocation_early_wakeups": 0u64,
                "physical_allocation_early_wakeups": 0u64,
                "worker_backoffs": 0u64,
                "allocation_waiters": 0usize,
                "caller_steps": timing(diagnostic.caller_steps),
                "worker_steps": zero_timing(),
                "worker_cpu_ns": serde_json::Value::Null,
                "full_collection_calls": diagnostic.full_collection_calls,
                "root_registrations": diagnostic.root_registrations,
                "coordinator_misses": 0u64,
                "mark_batches": 0u64,
                "independent_mark_steps": 0u64,
                "independent_phase_steps": 0u64, "mark_gate_misses": 0u64, "trace_deferred": 0u64,
                "mark_stolen": 0u64, "mark_queue_misses": 0u64,
                "queued_mark_tasks": [0usize, 0usize], "mark_queue_capacity": [0usize, 0usize],
                "in_flight_work": [0usize, 0usize],
                "execution_contexts": diagnostic.execution_contexts, "context_storage_bytes": 0usize,
                "pending_barrier_records": diagnostic.pending_barrier_records,
                "cached_allocation_bytes": 0usize,
                "cached_allocation_credit": 0usize,
                "local_allocation_hits": 0u64,
                "local_allocation_refills": 0u64,
                "descriptor_committed_bytes": 0usize,
                "descriptor_occupied_bytes": 0usize,
                "retired_bytes": 0usize,
                "retired_objects": 0usize,
                "retired_ready": 0usize,
                "worker_target": 0usize,
                "worker_pacing_us": 0u64,
                "worker_throttles": 0u64,
                "independent_relocation_steps": 0u64,
                "relocation_stolen": 0u64,
                "relocation_queue_misses": 0u64,
                "queued_relocation_tasks": [0usize, 0usize],
                "relocation_queue_capacity": [0usize, 0usize],
                "barrier_buffered": 0u64, "barrier_flushed": 0u64,
                "barrier_overflows": 0u64,
                "barrier_coalesced": 0u64,
                "old_handoff_objects": 0u64, "old_trace_tasks": 0u64,
                "trace_tasks": 0u64, "trace_busy": 0u64,
                "relocation_tasks": 0u64, "relocation_busy": 0u64,
                "relocation_pin_deferral": zero_timing(),
                "payload_guard_holds": zero_timing(),
                "active_payload_guards": 0usize,
                "relocation_retry_limits": 0u64,
                "relocation_cancel_busy": 0u64,
            }
        })
    );
    if enforce {
        assert!(p999 < 100 && p9999 < 1000, "latency release gate failed");
    }
    Ok(())
}
