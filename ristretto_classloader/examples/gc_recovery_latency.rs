//! Compare synchronous and asynchronous pressure recovery on a single-thread executor.
//! Usage: `gc_recovery_latency` [seconds=10] [workers=1; 0=cooperative] [heap MiB=16]
//!                            [compact=true] [mode=async|sync] [allocations per yield=8] [predictive=false] [root slots=false] [mark batch size=1] [independent marking=false] [metadata shards=1] [work stealing=false] [context roots=false] [barrier records=0] [local allocation buffers=false] [payload bytes=4096] [adaptive workers=false] [independent relocation=false] [cost aware relocation=false] [relocation reserve bytes=0] [diagnostics=true]
#![expect(clippy::print_stdout)]
#![recursion_limit = "512"]
#[path = "gc_support/histogram.rs"]
mod gc_support;
#[path = "gc_support/region_stats.rs"]
mod region_stats;

use gc_support::Histogram;
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{Configuration, GarbageCollector, TYPE_ID_BYTE_ARRAY, TimingStatistics};
use std::cell::Cell;
use std::future::Future;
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

#[expect(clippy::too_many_lines, reason = "self-contained comparison driver")]
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let seconds = argument(1, 10u64);
    let workers = argument(2, 1usize);
    let heap_mib = argument(3, 16usize);
    let compact = argument(4, true);
    let mode = argument(5, "async".to_owned());
    let batch_size = argument(6, 8u64).max(1);
    let predictive = argument(7, false);
    let root_slots = argument(8, false);
    let mark_batch_size = argument(9, 1usize);
    let independent_marking = argument(10, false);
    let metadata_shards = argument(11, 1usize);
    let work_stealing = argument(12, false);
    if !matches!(mode.as_str(), "sync" | "async") {
        return Err("mode must be sync or async".into());
    }
    let context_roots = argument(13, false);
    let barrier_records = argument(14, 0usize);
    let local_allocation = argument(15, false);
    let adaptive_workers = argument(17, false);
    let independent_relocation = argument(18, false);
    let cost_aware_relocation = argument(19, false);
    let relocation_reserve_bytes = argument(20, 0usize);
    let diagnostics_enabled = argument(21, true);
    let payload_bytes = argument(16, 4096usize).max(1);
    let concurrent_publication = argument(22, false);
    let overlapping_generations = argument(23, false);
    let region_shards = argument(24, 1usize);
    let old_collection_interval = argument(26, 0usize);
    let independent_phases = argument(25, false);
    let configuration = Configuration::builder()
        .diagnostics(diagnostics_enabled)
        .predictive_collection(predictive)
        .threads(workers)
        .max_heap_bytes(heap_mib.saturating_mul(1024 * 1024))
        .allocation_threshold(usize::MAX)
        .incremental_step_size(64)
        .build();
    let gc = GarbageCollector::with_config(configuration.clone());
    let initial_roots = gc.root_statistics();
    let initial_contexts = gc.diagnostics().execution_contexts;
    let execution_context = gc
        .execution_contexts_enabled()
        .then(|| gc.register_context());
    if workers != 0 {
        gc.start();
    }
    let mut operations = Histogram::default();
    let mut polls = Histogram::default();
    let mut timer_delay = Histogram::default();
    let end = Cell::new(None);
    let started = Instant::now();
    let mut count = 0u64;
    // The only long-lived roots are this fixed ring. Both modes yield every batch;
    // debt collection is disabled to compare recovery with optional prediction.
    {
        let workload = async {
            let result: Result<(), Box<dyn std::error::Error>> = async {
                let mut roots = vec![Value::Object(None); 512];
                while started.elapsed() < Duration::from_secs(seconds) {
                    let begin = Instant::now();
                    let value = if mode == "async" {
                        Value::Object(Some(
                            GcObject::try_from_primitive_iter_async(
                                &gc,
                                TYPE_ID_BYTE_ARRAY,
                                payload_bytes,
                                |_| Ok(7i8),
                            )
                            .await?,
                        ))
                    } else {
                        let data = vec![7i8; payload_bytes];
                        Value::Object(Some(GcObject::try_from_primitive_slice(
                            &gc,
                            TYPE_ID_BYTE_ARRAY,
                            &data,
                        )?))
                    };
                    let slot = usize::try_from(count % 512)?;
                    if let Some(root) = roots.get_mut(slot) {
                        *root = value;
                    }
                    operations.record(begin.elapsed());
                    count += 1;
                    if count.is_multiple_of(batch_size) {
                        tokio::task::yield_now().await;
                    }
                }
                Ok(())
            }
            .await;
            end.set(Some(tokio::time::Instant::now()));
            result
        };
        let mut workload = std::pin::pin!(workload);
        let measured = std::future::poll_fn(|context| {
            let begin = Instant::now();
            let result = if let Some(execution) = &execution_context {
                execution.with(|| workload.as_mut().poll(context))
            } else {
                workload.as_mut().poll(context)
            };
            polls.record(begin.elapsed());
            result
        });
        let observer = async {
            let mut interval = tokio::time::interval(Duration::from_millis(1));
            // Burst delivery preserves missed deadlines instead of hiding executor stalls.
            loop {
                let deadline = interval.tick().await;
                if end.get().is_some_and(|end| deadline > end) {
                    break;
                }
                timer_delay.record(deadline.elapsed());
            }
        };
        let (result, ()) = tokio::join!(measured, observer);
        result?;
    }
    let elapsed = started.elapsed().as_secs_f64();
    let diagnostics = gc.diagnostics();
    let during = gc.statistics()?;
    let scheduling = gc.scheduling_statistics();
    let roots = gc.root_statistics();
    if mode == "async" {
        assert_eq!(diagnostics.allocation_recovery.count, 0);
    }
    drop(execution_context);
    gc.stop()?;
    gc.collect_full()?;
    let statistics = gc.statistics()?;
    assert_eq!(statistics.live_objects, 0);
    let final_roots = gc.root_statistics();
    assert_eq!(final_roots.slot_roots, 0);
    assert_eq!(final_roots.compatibility_roots, 0);
    assert_eq!(final_roots.pages, initial_roots.pages);
    assert_eq!(final_roots.reserved_slots, 0);
    assert_eq!(final_roots.resident_pages, initial_roots.resident_pages);
    let final_work = gc.diagnostics();
    assert_eq!(final_work.pending_barrier_records, 0);
    assert_eq!(final_work.execution_contexts, initial_contexts);
    let zero_timing = || serde_json::json!({"count": 0u64, "total_ns": 0u64, "max_ns": 0u64});
    let timing = |value: TimingStatistics| serde_json::json!({"count": value.count, "total_ns": value.total_ns, "max_ns": value.max_ns});
    let histogram = |value: &Histogram| {
        serde_json::json!({
            "count": value.count, "p999_us": value.percentile_us(999, 1000),
            "p9999_us": value.percentile_us(9999, 10000), "max_ns": value.max_ns,
            "histogram_us": value.nonempty_buckets(),
        })
    };
    println!(
        "{}",
        serde_json::json!({
            "predictive": predictive, "root_slots": root_slots,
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
                "final_mark_queue_capacity": [0usize, 0usize], "final_slot_roots": final_roots.slot_roots,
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
            "mode": mode, "seconds": elapsed, "workers": workers, "compact": compact,
            "operations": count, "completed_per_second": Duration::from_secs(count).as_secs_f64() / elapsed,
            "batch_size": batch_size, "payload_bytes": payload_bytes, "retained_roots": 512,
            "max_heap_bytes": configuration.max_heap_bytes,
            "allocation_threshold": configuration.allocation_threshold,
            "incremental_step_size": configuration.incremental_step_size,
            "mark_batch_size": mark_batch_size,
            "independent_marking": independent_marking,
            "independent_phases": independent_phases,
            "concurrent_publication": concurrent_publication,
            "overlapping_generations": overlapping_generations,
            "old_collection_interval": old_collection_interval,
            "independent_relocation": independent_relocation,
            "cost_aware_relocation": cost_aware_relocation,
            "diagnostics_enabled": diagnostics_enabled,
            "relocation_reserve_bytes": relocation_reserve_bytes,
            "metadata_shards": metadata_shards,
            "region_shards": region_shards,
            "work_stealing": work_stealing,
            "context_roots": context_roots, "local_allocation_buffers": local_allocation, "adaptive_workers": adaptive_workers, "barrier_buffer_size": barrier_records,
            "max_pause_time_us": 0u64,
            "worker_yield_time_us": 0u64,
            "region_size": 0usize, "relocation_chunk_bytes": 0usize,
            "promotion_age": configuration.promotion_age, "full_collection_interval": configuration.full_collection_interval,
            "operation": histogram(&operations), "executor_poll": histogram(&polls), "timer_delay": histogram(&timer_delay),
            "inline_recovery": timing(diagnostics.allocation_recovery),
            "async_recovery": timing(diagnostics.async_allocation_recovery),
            "async_assists": diagnostics.async_assists,
            "allocation_early_wakeups": 0u64,
            "physical_allocation_early_wakeups": 0u64,
            "worker_backoffs": 0u64, "allocation_waiters": 0usize,
            "caller_steps": timing(diagnostics.caller_steps), "worker_steps": zero_timing(),
            "worker_cpu_ns": serde_json::Value::Null,
            "publication_read_wait": zero_timing(),
            "descriptor_publication": zero_timing(),
            "root_acquire": zero_timing(),
            "root_release": zero_timing(),
            "barrier_record": timing(diagnostics.barrier_record),
            "barrier_drain": zero_timing(),
            "publication_write_wait": zero_timing(),
            "active_publications": 0usize,
            "publication_transitions": 0u64,
            "publication_retries": 0u64,
            "coordinator_misses": 0u64,
            "mark_batches": 0u64,
            "independent_mark_steps": 0u64, "mark_gate_misses": 0u64, "trace_deferred": 0u64,
            "mark_stolen": 0u64, "mark_queue_misses": 0u64,
            "queued_mark_tasks": [0usize, 0usize], "mark_queue_capacity": [0usize, 0usize],
            "in_flight_work": [0usize, 0usize],
            "execution_contexts": diagnostics.execution_contexts, "context_storage_bytes": 0usize,
            "pending_barrier_records": diagnostics.pending_barrier_records,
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
            "relocation_tasks": 0u64,
            "relocation_busy": 0u64,
            "relocation_pin_deferral": zero_timing(),
            "payload_guard_holds": zero_timing(),
            "active_payload_guards": 0usize,
            "relocation_retry_limits": 0u64,
            "relocation_cancel_busy": 0u64,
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
            "old_collections": during.old_collections, "full_collections": during.full_collections, "bytes_freed": during.managed_bytes_freed,
            "final_live_objects": statistics.live_objects, "final_occupied_bytes": 0usize,
            "regions": region_stats::empty_snapshot(),
        })
    );
    Ok(())
}
